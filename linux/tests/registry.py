"""The smallest registry that `cr8 push` and `cr8 pull` can talk to. Usage: registry.py PORT"""
import hashlib, http.server, sys, uuid

blobs, manifests = {}, {}


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def answer(self, code, body=b"", **headers):
        self.send_response(code)
        for k, v in headers.items():
            self.send_header(k.replace("_", "-"), v)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def body(self):
        if self.headers.get("Transfer-Encoding") == "chunked":
            out = b""
            while n := int(self.rfile.readline(), 16):
                out += self.rfile.read(n)
                self.rfile.readline()
            self.rfile.readline()
            return out
        return self.rfile.read(int(self.headers.get("Content-Length", 0)))

    def do_GET(self):
        path, key = self.path.split("?")[0], self.path.split("/")[-1]
        if path == "/v2/":
            return self.answer(200)
        if "/manifests/" in path and key in manifests:
            kind, data = manifests[key]
            return self.answer(200, data, Content_Type=kind, Docker_Content_Digest="sha256:" + hashlib.sha256(data).hexdigest())
        if "/blobs/" in path and key in blobs:
            return self.answer(200, blobs[key])
        self.answer(404, b'{"errors":[{"code":"MANIFEST_UNKNOWN","message":"not here"}]}')

    do_HEAD = do_GET

    def do_POST(self):
        self.body()
        self.answer(202, Location=self.path.split("?")[0].rstrip("/") + "/" + uuid.uuid4().hex)

    def do_PUT(self):
        data = self.body()
        digest = "sha256:" + hashlib.sha256(data).hexdigest()
        if "/manifests/" in self.path:
            manifests[self.path.split("/")[-1]] = manifests[digest] = (self.headers["Content-Type"], data)
        elif digest in self.path.replace("%3A", ":"):
            blobs[digest] = data
        else:
            return self.answer(400, b"{}")
        self.answer(201, Docker_Content_Digest=digest)

    def log_message(self, *_):
        pass


http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
