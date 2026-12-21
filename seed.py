"""Seed keys: which saved prompt prefix (system messages + tool list) a chat request can start from."""
import hashlib, json

PREFIX_ROLES = ("system", "developer")

class Seed:
    """key names the seed file for a request's prompt prefix; first_turn says the request may be used to write it."""
    def __init__(self, key, first_turn):
        self.key, self.first_turn = key, first_turn

def seed_for(model, data, min_chars):
    """The Seed for a chat request body, or None when it has no prefix worth sharing.

    The prefix is what renders ahead of the first user turn and is the same for every new chat of one model preset: the
    leading system messages (role and content) and the tool list. Its hash is the key, so a changed prompt or tool set
    gets a new seed. A first turn is a request with exactly one user message after the prefix; anything else beside it
    (a tool call and its result, an injected context message) belongs to that same opening exchange. The state left by
    such a request is the prefix plus one exchange, which is what a seed should hold."""
    msgs = data.get("messages")
    if not isinstance(msgs, list):
        return None
    n = next((i for i, m in enumerate(msgs) if not isinstance(m, dict) or m.get("role") not in PREFIX_ROLES), len(msgs))
    lead = [[m.get("role"), m.get("content")] for m in msgs[:n]]
    tools = data.get("tools") or []
    if not lead and not tools:
        return None
    text = json.dumps([lead, tools], ensure_ascii=False, default=str)
    if len(text) < min_chars:
        return None
    first_turn = sum(1 for m in msgs[n:] if isinstance(m, dict) and m.get("role") == "user") == 1
    return Seed(f"{model}__seed-{hashlib.sha1(text.encode('utf-8', 'replace')).hexdigest()[:20]}", first_turn)
