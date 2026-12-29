//! Commands about images.
use super::{args, build, format, login, progress, terminal::{self, say, show}, *};
use crate::{Res, http::*};
use hyper::Method;
use serde_json::{Value, json};

/// "host:5000/a/b:tag" as name and tag. A digest counts as part of the name.
pub fn split_tag(s: &str) -> (String, String) {
    match s.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') && !s.contains('@') => (name.into(), tag.into()),
        _ => (s.into(), String::new()),
    }
}

pub async fn list(args: &[String]) -> Res<u8> {
    let a = args::read("images", args, &["a,all", "q,quiet", ",no-trunc", ",digests", "f,filter=", ",format=", ",tree"], true)?;
    no_more(&a, 1)?;
    let mut wanted = a.all("filter");
    wanted.extend(a.rest.first().map(|r| format!("reference={r}")));
    let list = get(&format!("/images/json?all={}&filters={}", a.on("all") as u8, filters(&wanted)?)).await?;
    let mut rows = vec![];
    for i in list.as_array().into_iter().flatten() {
        let mut names: Vec<(String, String)> = i["RepoTags"].as_array().into_iter().flatten().map(|t| split_tag(&text(t))).collect();
        if names.is_empty() {
            names.push(("<none>".into(), "<none>".into()));
        }
        for (name, tag) in names {
            let digest = i["RepoDigests"].as_array().into_iter().flatten().map(text).find_map(|d| d.split_once('@').filter(|d| d.0 == name).map(|d| d.1.to_owned())).unwrap_or("<none>".into());
            let created = i["Created"].as_i64().unwrap_or(0);
            rows.push(json!({ "Repository": name, "Tag": tag, "Digest": digest, "ID": id(&i["Id"], a.on("no-trunc")), "CreatedSince": if created > 0 { format!("{} ago", ago(now() - created)) } else { "N/A".into() }, "CreatedAt": date(created), "Size": size(i["Size"].as_f64().unwrap_or(0.0)) }));
        }
    }
    if a.on("quiet") {
        show(1, rows.iter().map(|r| format!("{}\n", text(&r["ID"]))).collect::<String>().as_bytes());
        return Ok(0);
    }
    let mut columns = vec![("REPOSITORY", "Repository"), ("TAG", "Tag"), ("IMAGE ID", "ID"), ("CREATED", "CreatedSince"), ("SIZE", "Size")];
    if a.on("digests") {
        columns.insert(2, ("DIGEST", "Digest"));
    }
    show(1, format::list(&rows, &columns, a.get("format"))?.as_bytes());
    Ok(0)
}

/// Downloads an image and shows how far it is.
/// The TCP ports that an image says its program listens on.
pub async fn image_ports(name: &str) -> Res<Vec<u16>> {
    let v = get(&format!("/images/{}/json", path(name))).await?;
    Ok(v["Config"]["ExposedPorts"].as_object().into_iter().flatten().filter_map(|(p, _)| p.strip_suffix("/tcp").unwrap_or(p).parse().ok()).collect())
}

pub async fn pull_one(image: &str, platform: &str, quiet: bool) -> Res<()> {
    let mut layers = progress::Layers::new();
    pull_with(image, platform, |v| if !quiet { layers.show(v) }).await
}

pub async fn pull_with(image: &str, platform: &str, mut each: impl FnMut(&Value)) -> Res<()> {
    let (name, tag) = split_tag(image);
    let tag = if tag.is_empty() && !name.contains('@') { "latest".into() } else { tag };
    let headers: Vec<_> = login::header(image).await.into_iter().collect();
    let res = call_with(Method::POST, &format!("/images/create?fromImage={}&tag={}&platform={}", enc(&name), enc(&tag), enc(platform)), empty(), &headers).await?;
    progress::lines(res, |v| {
        progress::problem(&v)?;
        each(&v);
        Ok(())
    })
    .await
}

pub async fn pull(args: &[String]) -> Res<u8> {
    let a = args::read("pull", args, &["q,quiet", "a,all-tags", ",platform=", ",disable-content-trust"], true)?;
    if a.on("all-tags") {
        return Err("cr8 pull --all-tags is not supported; name the tags you need".into());
    }
    if a.rest.is_empty() {
        return Err("which image? For example: cr8 pull nginx".into());
    }
    let platform = a.get("platform").map(str::to_owned).unwrap_or_else(default_platform);
    for image in &a.rest {
        pull_one(image, &platform, a.on("quiet")).await?;
        say(image);
    }
    Ok(0)
}

pub async fn push(args: &[String]) -> Res<u8> {
    let a = args::read("push", args, &["q,quiet", "a,all-tags", ",platform=", ",disable-content-trust"], true)?;
    let [image] = &a.rest[..] else { return Err("which image?".into()) };
    if a.on("all-tags") {
        return Err("cr8 push --all-tags is not supported; push the tags one by one".into());
    }
    let (name, tag) = split_tag(image);
    // The engine wants this header even when nobody is signed in.
    let headers = [login::header(image).await.unwrap_or_else(|| ("X-Registry-Auth", base64_encode(b"{}")))];
    let res = call_with(Method::POST, &format!("/images/{}/push?tag={}", name.split('/').map(enc).collect::<Vec<_>>().join("/"), enc(first_of(&tag, "latest"))), empty(), &headers).await?;
    let mut layers = progress::Layers::new();
    progress::lines(res, |v| {
        progress::problem(&v)?;
        if !a.on("quiet") {
            layers.show(&v);
        }
        Ok(())
    })
    .await?;
    if a.on("quiet") {
        say(image);
    }
    Ok(0)
}

fn first_of<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a.is_empty() { b } else { a }
}

/// An image's name inside an address, whose slashes stay.
pub fn path(image: &str) -> String {
    image.split('/').map(enc).collect::<Vec<_>>().join("/")
}

pub async fn rm(args: &[String]) -> Res<u8> {
    let a = args::read("rmi", args, &["f,force", ",no-prune", ",platform="], true)?;
    if a.rest.is_empty() {
        return Err("which image?".into());
    }
    let mut code = 0;
    // One after the other: two names may be the same image.
    for image in &a.rest {
        match call(Method::DELETE, &format!("/images/{}?force={}&noprune={}", path(image), a.on("force") as u8, a.on("no-prune") as u8), empty()).await {
            Ok(r) => {
                for d in json_body(r).await?.as_array().into_iter().flatten() {
                    say(&if d["Untagged"].is_string() { format!("Untagged: {}", text(&d["Untagged"])) } else { format!("Deleted: {}", text(&d["Deleted"])) });
                }
            }
            Err(e) => {
                eprintln!("cr8: {e}");
                code = 1;
            }
        }
    }
    Ok(code)
}

pub async fn tag(args: &[String]) -> Res<u8> {
    let a = args::read("tag", args, &[], true)?;
    let [from, to] = &a.rest[..] else { return Err("usage: cr8 tag IMAGE NEW_NAME".into()) };
    let (name, tag) = split_tag(to);
    post(&format!("/images/{}/tag?repo={}&tag={}", path(from), enc(&name), enc(&tag)), Value::Null).await.map(|()| 0)
}

pub async fn save(args: &[String]) -> Res<u8> {
    let a = args::read("save", args, &["o,output=", ",platform="], true)?;
    if a.rest.is_empty() {
        return Err("which images?".into());
    }
    let names: Vec<String> = a.rest.iter().map(|n| format!("names={}", enc(n))).collect();
    save_to(call(Method::GET, &format!("/images/get?{}", names.join("&")), empty()).await?, a.get("output")).await
}

pub async fn load(args: &[String]) -> Res<u8> {
    let a = args::read("load", args, &["i,input=", "q,quiet", ",platform="], true)?;
    let file = a.get("input").map(str::to_owned);
    if file.is_none() && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return Err("which file? For example: cr8 load -i images.tar".into());
    }
    let body = from_file(file)?;
    let res = call_with(Method::POST, &format!("/images/load?quiet={}", a.on("quiet") as u8), body, &[("Content-Type", "application/x-tar".into())]).await?;
    let mut layers = progress::Layers::new();
    progress::lines(res, |v| {
        progress::problem(&v)?;
        if let Some(s) = v["stream"].as_str() {
            show(1, s.as_bytes());
        }
        if !a.on("quiet") {
            layers.show(&v);
        }
        Ok(())
    })
    .await?;
    Ok(0)
}

fn from_file(name: Option<String>) -> Res<Body> {
    let file = name.map(|f| std::fs::File::open(&f).map_err(|e| format!("{f}: {e}"))).transpose()?;
    Ok(build::upload(move |out| match file {
        Some(mut f) => std::io::copy(&mut f, out).map(drop),
        None => std::io::copy(&mut std::io::stdin().lock(), out).map(drop),
    }))
}

pub async fn import(args: &[String]) -> Res<u8> {
    let a = args::read("import", args, &["c,change=", "m,message=", ",platform="], true)?;
    let (file, name) = match &a.rest[..] {
        [f] => (f, String::new()),
        [f, n] => (f, n.clone()),
        _ => return Err("usage: cr8 import FILE [IMAGE]".into()),
    };
    if file.contains("://") {
        return Err("download the file first, then import it".into());
    }
    let (repo, tag) = split_tag(&name);
    let changes: String = a.all("change").iter().map(|c| format!("&changes={}", enc(c))).collect();
    let body = from_file((file != "-").then(|| file.clone()))?;
    let res = call_with(Method::POST, &format!("/images/create?fromSrc=-&repo={}&tag={}&message={}&platform={}{changes}", enc(&repo), enc(&tag), enc(&a.text("message")), enc(&a.text("platform"))), body, &[("Content-Type", "application/x-tar".into())]).await?;
    progress::lines(res, |v| {
        progress::problem(&v)?;
        if let Some(s) = v["status"].as_str() {
            say(s);
        }
        Ok(())
    })
    .await?;
    Ok(0)
}

pub async fn history(args: &[String]) -> Res<u8> {
    let a = args::read("history", args, &["q,quiet", ",no-trunc", "H,human", ",format=", ",platform="], true)?;
    let [image] = &a.rest[..] else { return Err("which image?".into()) };
    let whole = a.on("no-trunc");
    let list = get(&format!("/images/{}/history", path(image))).await?;
    let rows: Vec<Value> = list.as_array().into_iter().flatten().map(|h| {
        let mut by = text(&h["CreatedBy"]).replace('\t', " ");
        if !whole && by.chars().count() > 45 {
            by = by.chars().take(44).chain(['…']).collect();
        }
        let created = h["Created"].as_i64().unwrap_or(0);
        json!({ "ID": id(&h["Id"], whole), "CreatedSince": if created > 0 { format!("{} ago", ago(now() - created)) } else { "N/A".into() }, "CreatedAt": date(created), "CreatedBy": by, "Size": size(h["Size"].as_f64().unwrap_or(0.0)), "Comment": text(&h["Comment"]) })
    }).collect();
    if a.on("quiet") {
        rows.iter().for_each(|r| say(&text(&r["ID"])));
        return Ok(0);
    }
    show(1, format::list(&rows, &[("IMAGE", "ID"), ("CREATED", "CreatedSince"), ("CREATED BY", "CreatedBy"), ("SIZE", "Size"), ("COMMENT", "Comment")], a.get("format"))?.as_bytes());
    Ok(0)
}

pub async fn prune(args: &[String]) -> Res<u8> {
    let a = args::read("image prune", args, &["a,all", "f,force", ",filter="], true)?;
    if !a.on("force") && !terminal::ask(if a.on("all") { "This deletes all images that no container uses. Go on?" } else { "This deletes all images without a name. Go on?" }) {
        return Ok(1);
    }
    prune_now(a.on("all"), &a.all("filter")).await.map(|()| 0)
}

pub async fn prune_now(all: bool, wanted: &[String]) -> Res<()> {
    let mut wanted = wanted.to_vec();
    wanted.push(format!("dangling={}", !all));
    let v = json_body(call(Method::POST, &format!("/images/prune?filters={}", filters(&wanted)?), empty()).await?).await?;
    let list: Vec<String> = v["ImagesDeleted"].as_array().into_iter().flatten().map(|d| if d["Untagged"].is_string() { format!("untagged: {}", text(&d["Untagged"])) } else { format!("deleted: {}", text(&d["Deleted"])) }).collect();
    deleted("Images", &json!(list), &v["SpaceReclaimed"]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_tags() {
        for (s, name, tag) in [("nginx", "nginx", ""), ("a/b:1", "a/b", "1"), ("localhost:5000/a", "localhost:5000/a", ""), ("h:5/a:t", "h:5/a", "t"), ("a@sha256:ff", "a@sha256:ff", "")] {
            assert_eq!(split_tag(s), (name.into(), tag.into()), "{s}");
        }
    }
}
