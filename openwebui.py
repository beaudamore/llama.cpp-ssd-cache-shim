"""Open WebUI client: does a chat still exist? Used by the cleanup sweep."""
import http.client, urllib.parse

class OpenWebUI:
    def __init__(self, cfg):
        self.url, self.key = cfg.openwebui_url, cfg.openwebui_api_key

    @property
    def configured(self):
        return bool(self.url and self.key)

    def _get(self, path):
        u = urllib.parse.urlsplit(self.url)
        cls = http.client.HTTPSConnection if u.scheme == "https" else http.client.HTTPConnection
        conn = cls(u.hostname, u.port, timeout=30)
        try:
            conn.request("GET", f"{u.path}{path}", headers={"Authorization": f"Bearer {self.key}", "Accept": "application/json"})
            resp = conn.getresponse(); resp.read()
        finally:
            conn.close()
        return resp.status

    def key_valid(self):
        """Canary before a sweep: the chat list answers 200 only to a valid key. A bad key answers 401 everywhere,
        which would otherwise look like every chat had been deleted."""
        return self._get("/api/v1/chats/?page=1") == 200

    def chat_exists(self, chat_id):
        """Open WebUI answers 401 (not 404) for a chat that does not exist or that the key's user may not read; a
        plain 404 only comes from a wrong URL. With the key verified by the canary, both mean the file can go."""
        st = self._get(f"/api/v1/chats/{urllib.parse.quote(chat_id)}")
        if st == 200:
            return True
        if st in (401, 404):
            return False
        raise RuntimeError(f"Open WebUI returned {st} for chat {chat_id}; not deleting")
