#!/usr/bin/env python3
"""The Google login for the Google Workspace MCP servers (tasks, gmail,
calendar, drive): the OAuth authorization code flow, with PKCE and a
loopback redirect. Run it once, and again only when Google revokes the
refresh token (the daemon then logs invalid_grant).

Everything comes from the Nous config: the [[mcp.server]] entries with
a refresh_file give the client id, the client secret file, the refresh
token file (shared by all of them) and the access token files.

Usage: python scripts/google_login.py [--config PATH] [--account EMAIL]

The browser opens on Google's consent page; after "Allow" the refresh
token is written to refresh_file and the first access token to every
token_file. Restart the daemon afterwards. See docs/authentication.md.
"""
import argparse
import base64
import hashlib
import http.server
import json
import os
import secrets
import sys
import threading
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request
import webbrowser

AUTH_URL = "https://accounts.google.com/o/oauth2/v2/auth"
TOKEN_URL = "https://oauth2.googleapis.com/token"
PORT = 8099
REDIRECT = "http://127.0.0.1:%d/callback" % PORT
WAIT_SECONDS = 600
SCOPES = [
    "openid",
    "email",
    "https://www.googleapis.com/auth/tasks",
    "https://www.googleapis.com/auth/gmail.modify",
    "https://www.googleapis.com/auth/calendar.events",
    "https://www.googleapis.com/auth/drive.file",
    "https://www.googleapis.com/auth/drive.readonly",
]


def default_config():
    return os.path.join(os.environ["LOCALAPPDATA"], "Nous", "config.toml")


def google_servers(config_path):
    with open(config_path, "rb") as f:
        cfg = tomllib.load(f)
    servers = [s for s in cfg.get("mcp", {}).get("server", []) if s.get("refresh_file")]
    if not servers:
        sys.exit("no [[mcp.server]] with refresh_file in %s" % config_path)
    ids = {s.get("client_id", "") for s in servers}
    refresh = {s["refresh_file"] for s in servers}
    if len(ids) != 1 or "" in ids or len(refresh) != 1:
        sys.exit("the google servers must share one client_id and one refresh_file")
    return servers


def write_atomic(path, text):
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8", newline="") as f:
        f.write(text)
    os.replace(tmp, path)


def email_of(id_token):
    try:
        payload = id_token.split(".")[1]
        payload += "=" * (-len(payload) % 4)
        return json.loads(base64.urlsafe_b64decode(payload)).get("email", "?")
    except (IndexError, ValueError):
        return "?"


class Callback(http.server.BaseHTTPRequestHandler):
    result = {}

    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        params = urllib.parse.parse_qs(u.query)
        if u.path != "/callback" or not ("code" in params or "error" in params):
            self.send_response(404)
            self.end_headers()
            return
        if "code" in params:
            Callback.result["code"] = params["code"][0]
            Callback.result["state"] = params.get("state", [""])[0]
            body = b"ok - podes fechar esta janela."
            self.send_response(200)
        else:
            Callback.result["error"] = params["error"][0]
            body = params["error"][0].encode("utf-8")
            self.send_response(400)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def main():
    ap = argparse.ArgumentParser(description="Google login for the Nous MCP servers")
    ap.add_argument("--config", default=default_config())
    ap.add_argument("--account", default="", help="email to preselect in the browser")
    args = ap.parse_args()

    servers = google_servers(args.config)
    client_id = servers[0]["client_id"]
    refresh_file = servers[0]["refresh_file"]
    secret_file = servers[0].get("client_secret_file", "")
    secret = ""
    if secret_file:
        with open(secret_file, encoding="utf-8") as f:
            secret = f.read().strip()

    verifier = secrets.token_urlsafe(64)
    challenge = base64.urlsafe_b64encode(
        hashlib.sha256(verifier.encode("ascii")).digest()).decode("ascii").rstrip("=")
    state = secrets.token_urlsafe(24)
    query = {
        "response_type": "code",
        "client_id": client_id,
        "redirect_uri": REDIRECT,
        "scope": " ".join(SCOPES),
        "access_type": "offline",
        "prompt": "consent",
        "code_challenge": challenge,
        "code_challenge_method": "S256",
        "state": state,
    }
    if args.account:
        query["login_hint"] = args.account

    srv = http.server.HTTPServer(("127.0.0.1", PORT), Callback)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    url = AUTH_URL + "?" + urllib.parse.urlencode(query)
    print("a abrir o browser; se nao abrir, usa este endereco:\n" + url, flush=True)
    webbrowser.open(url)
    deadline = time.time() + WAIT_SECONDS
    while time.time() < deadline and not Callback.result:
        time.sleep(1)
    srv.shutdown()

    res = Callback.result
    if "error" in res:
        sys.exit("google recusou: %s" % res["error"])
    if "code" not in res:
        sys.exit("timeout: o browser nao voltou com a autorizacao")
    if res.get("state") != state:
        sys.exit("state diferente: resposta ignorada")

    form = {
        "code": res["code"],
        "client_id": client_id,
        "redirect_uri": REDIRECT,
        "grant_type": "authorization_code",
        "code_verifier": verifier,
    }
    if secret:
        form["client_secret"] = secret
    req = urllib.request.Request(
        TOKEN_URL, data=urllib.parse.urlencode(form).encode("utf-8"),
        headers={"Content-Type": "application/x-www-form-urlencoded"}, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            tok = json.loads(r.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        sys.exit("troca do code falhou: http %s %s" % (e.code, e.read().decode("utf-8", "replace")[:400]))

    rt = tok.get("refresh_token")
    at = tok.get("access_token", "")
    if not rt:
        sys.exit("o google nao devolveu refresh_token")
    write_atomic(refresh_file, rt)
    for s in servers:
        if at and s.get("token_file"):
            write_atomic(s["token_file"], at)
    granted = set((tok.get("scope") or "").split())
    missing = [s for s in SCOPES if s not in granted and s not in ("openid", "email")]
    print("LOGIN OK: conta %s" % email_of(tok.get("id_token", "")))
    print("servidores: %s" % ", ".join(s.get("name", "?") for s in servers))
    if missing:
        print("AVISO: scopes nao concedidos: %s" % ", ".join(missing))
    print("reinicia o daemon para os servidores voltarem a ligar")


if __name__ == "__main__":
    main()
