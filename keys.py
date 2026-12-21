"""Conversation keys: which slot and which file a request maps to."""
import hashlib

NON_SAVED_PREFIXES = ("temporary:", "local:", "channel:")   # Open WebUI chat ids that are never stored in its DB

def classify(cfg, model_alias, headers, data):
    """Returns (key, chat_id, source, persist). source: openwebui | hash | task. headers are lower-cased."""
    model = str(data.get("model") or model_alias)
    chat_id = (headers.get(cfg.chat_id_header) or "").strip()
    task = (headers.get(cfg.task_header) or "").strip()
    if not chat_id:
        md = data.get("metadata") if isinstance(data.get("metadata"), dict) else {}
        chat_id = str(md.get("chat_id") or "").strip()
        task = task or str(md.get("task") or "").strip()
    if task:
        return f"task:{task}:{chat_id or conversation_hash(data)}", chat_id or None, "task", False
    if chat_id:
        saved = not chat_id.startswith(NON_SAVED_PREFIXES)
        return f"{model}__{chat_id}", chat_id, "openwebui", saved
    return f"{model}__h-{conversation_hash(data)}", None, "hash", cfg.persist_fallback

def conversation_hash(data):
    """Stable id for clients without chat ids: system prompt + first user turn."""
    msgs = data.get("messages") or []
    parts = ["s:" + str(m.get("content"))[:4000] for m in msgs if m.get("role") == "system"]
    first_user = next((m for m in msgs if m.get("role") == "user"), None)
    if first_user:
        parts.append("u:" + str(first_user.get("content"))[:4000])
    if not parts:
        parts.append("p:" + str(data.get("prompt"))[:4000])
    return hashlib.sha1("\n".join(parts).encode()).hexdigest()[:20]
