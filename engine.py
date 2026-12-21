"""The policy: slot pinning with save-before-evict and restore-on-return, idle saves, cleanup."""
import hashlib, os, threading, time
from openwebui import OpenWebUI
from seeding import Seeder
from shimlog import log
from slots import Slots
from store import Store
from upstream import Upstream

class Engine:
    def __init__(self, cfg):
        self.cfg = cfg
        self.up = Upstream(cfg)
        self.store = Store(cfg)
        self.openwebui = OpenWebUI(cfg)
        self.slots = None
        self.seeder = None
        self.reserved = set()      # slots named in MODEL_SLOTS; models not listed there never use them
        self.model_alias = None
        self.stop = threading.Event()

    # -- startup ------------------------------------------------------------------------------------------------------
    def connect(self):
        """Wait for llama-server, read its slot count and model, and load the SSD index against that stamp."""
        while True:
            try:
                st, props = self.up.props()
                if st == 200 and "total_slots" in props:
                    break
                log("warn", f"llama-server /props returned {st}; retrying")
            except OSError as e:
                log("warn", f"llama-server not reachable on {self.cfg.upstream_host}:{self.cfg.upstream_port} ({e}); retrying")
            time.sleep(5)
        n = int(props["total_slots"])
        self.model_alias = props.get("model_alias") or os.path.basename(props.get("model_path", "model"))
        n_ctx_slot = (props.get("default_generation_settings") or {}).get("n_ctx")
        stamp = hashlib.sha1(f"{props.get('model_path')}|{n_ctx_slot}|{n}".encode()).hexdigest()[:16]
        self.set_slots(n)
        self.reserved = set().union(*self.cfg.model_slots.values()) if self.cfg.model_slots else set()
        bad = sorted(i for i in self.reserved if i < 0 or i >= n)
        if bad:
            raise SystemExit(f"MODEL_SLOTS names slot(s) {bad} but llama-server has {n} slots (0..{n - 1})")
        if len(self.reserved) >= n:
            raise SystemExit("MODEL_SLOTS reserves every slot; models not listed there would never get one")
        self.store.load(stamp)
        log("info", f"llama-server: model {self.model_alias}, {n} slots, n_ctx/slot {n_ctx_slot}, stamp {stamp}"
                    + (f"; reserved {dict((m, sorted(v)) for m, v in self.cfg.model_slots.items())}" if self.reserved else ""))

    def set_slots(self, n):
        self.slots = Slots(n)
        self.seeder = Seeder(self.cfg, self.slots, self.store, self._save, self._restore)

    def _allowed(self, model):
        """Slots a request for this model may use: the ones reserved for it, or every slot nobody reserved."""
        return self.cfg.model_slots.get(model) or (set(self.slots.t) - self.reserved)

    # -- slot operations ----------------------------------------------------------------------------------------------
    def _save(self, i, as_key=None, as_source=None):
        """Write slot i to SSD. The caller holds the slot busy. as_key / as_source save it under another name than its
        conversation's (a seed); the index entry keeps the conversation's chat id either way."""
        s = self.slots.t[i]
        key, source = as_key or s["key"], as_source or s["source"]
        name = Store.filename(key)
        try:
            st, r = self.up.slot(i, "save", name)
        except OSError as e:
            log("warn", f"slot {i} save failed: {e}"); return False
        if st != 200:
            log("warn", f"slot {i} save rejected ({st}): {r}"); return False
        self.store.put(name, s["model"], key, s["chat_id"], source, r.get("n_saved", 0), r.get("n_written", 0))
        log("info", f"slot {i} -> SSD {name} ({r.get('n_saved')} tokens, {r.get('n_written', 0) / 2**20:.0f} MiB, "
                    f"{r.get('timings', {}).get('save_ms', 0):.0f} ms)")
        return True

    def _restore(self, i, name):
        try:
            st, r = self.up.slot(i, "restore", name)
        except OSError as e:
            log("warn", f"slot {i} restore failed: {e}"); return False
        if st != 200:
            log("warn", f"slot {i} restore of {name} rejected ({st}): {r}; dropping file"); self.store.remove(name); return False
        self.store.touch(name)
        log("info", f"SSD {name} -> slot {i} ({r.get('n_restored')} tokens, {r.get('timings', {}).get('restore_ms', 0):.0f} ms)")
        return True

    def acquire(self, key, chat_id, source, persist, model, seed=None):
        """Pin key to a slot, evicting (and saving) another conversation if needed. Returns the slot id, marked busy.
        seed (from Seeder.seed) is used only when the conversation is not on a slot and has no file on SSD."""
        sl = self.slots
        with sl.cond:
            while True:
                i = sl.find(key)
                if i is not None and not sl.t[i]["writing"]:
                    s = sl.t[i]; s["busy"] += 1; s["last_used"] = time.time()
                    return i
                if i is None:
                    i = sl.victim(self._allowed(model))
                    if i is not None:
                        break
                sl.cond.wait(1.0)      # no idle slot, or this conversation's slot is being written as a seed
            s = sl.t[i]; s["busy"] += 1
            evict = dict(s)
        try:
            if evict["key"] is not None and evict["dirty"] and evict["persist"] and self.cfg.save_on_evict:
                log("info", f"slot {i}: evicting {evict['key']} for {key}")
                self._save(i)
            name = Store.filename(key)
            with sl.cond:
                s.update(key=key, name=name, model=model, chat_id=chat_id, source=source, persist=persist,
                         dirty=False, seed=None, last_used=time.time())
            if persist and self.store.has(name):
                self._restore(i, name)
            elif seed:
                self.seeder.start(i, seed, persist)
            return i
        except Exception:
            sl.free(i)
            raise

    def release(self, i, ok):
        """End of a request. Returns the thread writing the slot as a seed, if one was started (the slot stays busy until
        it ends), else None."""
        with self.slots.cond:
            s = self.slots.t[i]
            s["last_used"] = time.time()
            if ok:
                s["dirty"] = True
            writer = self.seeder.finish(i, ok)
            if writer is None:
                self.slots.free(i)
            return writer

    # -- background ---------------------------------------------------------------------------------------------------
    def idle_saver(self):
        while not self.stop.wait(10):
            self.flush(idle_for=self.cfg.idle_save_seconds)

    def flush(self, idle_for=0):
        """Save every dirty persistent idle slot that has been idle at least idle_for seconds. Returns the count.
        A flush of everything (idle_for 0: --flush, shutdown) first lets a running seed write finish, so that slot's own
        conversation is saved too."""
        if not idle_for:
            self.seeder.wait(60)
        saved = 0
        for i in list(self.slots.t):
            with self.slots.cond:
                s = self.slots.t[i]
                if not (s["dirty"] and s["persist"] and s["busy"] == 0 and time.time() - s["last_used"] >= idle_for):
                    continue
                s["busy"] += 1
            try:
                if self._save(i):
                    with self.slots.cond:
                        s["dirty"] = False
                    saved += 1
            finally:
                self.slots.free(i)
        return saved

    def reconciler(self):
        if self.cfg.reconcile_minutes <= 0:
            return
        while not self.stop.wait(self.cfg.reconcile_minutes * 60):
            try:
                self.reconcile()
            except Exception as e:
                log("warn", f"reconcile failed: {e}")

    def reconcile(self):
        """Delete files for chats Open WebUI no longer has (a chat's own file, and a seed written from its first turn),
        then enforce age and size limits. Returns names removed."""
        removed = []
        if self.openwebui.configured:
            if not self.openwebui.key_valid():
                raise RuntimeError("Open WebUI rejected the API key (chat list did not return 200); not deleting")
            for name, chat_id in self.store.openwebui_entries():
                if not self.openwebui.chat_exists(chat_id):
                    self.store.remove(name); removed.append(name)
                    with self.slots.cond:
                        for s in self.slots.t.values():
                            if s["name"] == name:
                                s["persist"] = False   # still on the GPU, but never write it back
        removed += self.store.enforce(self.cfg.max_age_days, self.cfg.max_bytes)
        log("info", f"reconcile: {len(removed)} files removed, {len(self.store.files)} kept, {self.store.total_bytes() / 2**20:.0f} MiB")
        return removed

    def status(self):
        return {"model": self.model_alias, "slots": self.slots.snapshot(),
                "reserved": {m: sorted(v) for m, v in self.cfg.model_slots.items()},
                "ssd": {"files": len(self.store.files), "bytes": self.store.total_bytes(), "dir": self.store.dir}}
