"""A stand-in for GitHub: signing in, the list of repositories, and cloning them. Needs git.
   github.py PORT FOLDER    serves the bare repositories FOLDER/OWNER/NAME.git to whoever has the token "good"
"""
import base64, http.server, json, os, re, subprocess, sys

port, root = int(sys.argv[1]), sys.argv[2]
asked = 0


def repositories():
    for owner in sorted(os.listdir(root)):
        for name in sorted(os.listdir(f"{root}/{owner}")):
            yield f"{owner}/{name.removesuffix('.git')}"


def tree(repo, deep, folder=""):
    """What is in a folder, and with `deep` also what is in the folders in there."""
    entries = []
    for line in subprocess.run(["git", "-C", f"{root}/{repo}.git", "ls-tree", f"HEAD:{folder}"], capture_output=True, text=True).stdout.splitlines():
        kind, name = line.split()[1], line.split("\t")[1]
        entries.append({"name": name, "type": kind} | ({"object": tree(repo, False, name)} if deep and kind == "tree" else {}))
    return {"entries": entries}


class Handler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *args):
        super().__init__(*args, directory=root)

    def log_message(self, *args):
        pass

    def say(self, value, code=200):
        body = json.dumps(value).encode()
        self.send_response(code)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        global asked
        body = self.rfile.read(int(self.headers["Content-Length"])).decode()
        if self.path == "/login/device/code":
            return self.say({"device_code": "d", "user_code": "ABCD-1234", "verification_uri": f"http://localhost:{port}/login/device", "interval": 0, "expires_in": 9} if "client_id=app" in body else {"error": "x", "error_description": "no such app"})
        if self.path == "/login/oauth/access_token":
            asked += 1
            return self.say({"access_token": "good"} if asked % 3 == 0 else {"error": "authorization_pending"})
        if self.headers["Authorization"] != "Bearer good":
            return self.say({"message": "Bad credentials"}, 401)
        asked_for = json.loads(body)
        some = re.findall(r'(r\d+):repository\(owner:"(.*?)",name:"(.*?)"\)', asked_for["query"])
        if some:
            return self.say({"data": {"viewer": {"login": "me"}} | {key: {"t": tree(f"{owner}/{name}", True)} for key, owner, name in some}})
        if "repositories" not in asked_for["query"]:
            return self.say({"data": {"viewer": {"login": "me"}}})
        # One on each page, to see that all pages are read.
        all, at = list(repositories()), int(asked_for["variables"]["after"] or 0)
        node = {"nameWithOwner": all[at], "description": "Sample", "isPrivate": True, "pushedAt": "2026-12-01T10:00:00Z", "primaryLanguage": None, "t": tree(all[at], False)}
        package = subprocess.run(["git", "-C", f"{root}/{all[at]}.git", "show", "HEAD:package.json"], capture_output=True, text=True)
        node["p"] = {"text": package.stdout} if package.returncode == 0 else None
        self.say({"data": {"viewer": {"repositories": {"pageInfo": {"hasNextPage": at + 1 < len(all), "endCursor": str(at + 1)}, "nodes": [node]}}}})

    def do_GET(self):
        if self.headers["Authorization"] != "Basic " + base64.b64encode(b"x-access-token:good").decode():
            self.send_response(401)
            self.send_header("WWW-Authenticate", "Basic")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        super().do_GET()


http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
