//! Sends images to a registry.
use super::registry::{Registry, split};
use super::web::{self, Answer};
use crate::{Res, http::enc};

impl Registry {
    fn send(&mut self, method: &str, url: &str, kind: &str, body: Option<&std::path::Path>) -> Res<Answer> {
        for signed_in in [false, true] {
            let (secure, host, port, path) = split(url)?;
            // An upload may be sent to a storage server, which must not see the registry's password.
            let ours = split(&self.base)?.1 == host;
            let auth = if ours && !self.auth.is_empty() { format!("Authorization: {}\r\n", self.auth) } else { String::new() };
            let answer = web::send(&self.line, method, secure, host, port, path, &format!("Content-Type: {kind}\r\n{auth}"), body)?;
            match answer.status {
                401 if !signed_in => {
                    self.access = "pull,push";
                    self.auth = self.sign_in(&answer.header("WWW-Authenticate").unwrap_or_default())?;
                }
                401 | 403 => break,
                _ => return Ok(answer),
            }
        }
        Err(format!("{} does not let you push to {}. Sign in with 'cr8 login' first", self.image.host, self.image.repo).into())
    }

    /// Sends a file unless the registry has it. Returns whether it was new.
    pub fn upload(&mut self, file: &std::path::Path, digest: &str) -> Res<bool> {
        let (base, kind) = (self.base.clone(), "application/octet-stream");
        if self.send("HEAD", &format!("{base}/blobs/{digest}"), kind, None)?.status == 200 {
            return Ok(false);
        }
        let start = self.send("POST", &format!("{base}/blobs/uploads/"), kind, None)?;
        let to = start.header("Location").filter(|_| start.status == 202).ok_or_else(|| format!("{} did not accept the upload (error {})", self.image.host, start.status))?;
        let to = if to.starts_with('/') { format!("{}{to}", &base[..base.find("/v2/").unwrap_or(0)]) } else { to };
        let end = self.send("PUT", &format!("{to}{}digest={}", if to.contains('?') { '&' } else { '?' }, enc(digest)), kind, Some(file))?;
        if end.status != 201 {
            return Err(format!("{} did not accept a layer (error {})", self.image.host, end.status).into());
        }
        Ok(true)
    }

    pub fn publish(&mut self, tag: &str, manifest: &std::path::Path) -> Res<()> {
        let url = format!("{}/manifests/{tag}", self.base);
        match self.send("PUT", &url, "application/vnd.oci.image.manifest.v1+json", Some(manifest))?.status {
            201 | 200 => Ok(()),
            code => Err(format!("{} did not accept the image (error {code})", self.image.host).into()),
        }
    }
}
