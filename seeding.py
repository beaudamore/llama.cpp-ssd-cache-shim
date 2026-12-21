"""Seeds for new chats: restore a saved prompt prefix into a conversation that has no file, and write that prefix once."""
import threading
from seed import seed_for
from store import Store

class Seeder:
    """save(i, key, source) and restore(i, name) are the engine's slot operations; both return True on success."""
    def __init__(self, cfg, slots, store, save, restore):
        self.cfg, self.slots, self.store, self.save, self.restore = cfg, slots, store, save, restore
        self.pending = set()   # seed file names some slot is about to write, so two new chats do not write the same one

    def seed(self, model, source, data):
        """The seed a request may start from or write (see seed.py), or None: seeding off, a task, or no usable prefix."""
        if not self.cfg.seed_new_chats or source == "task":
            return None
        return seed_for(model, data, self.cfg.seed_min_chars)

    def start(self, i, seed, persist):
        """Slot i now belongs to a conversation with no file of its own. Restore its prompt prefix's seed if there is one;
        otherwise, on a first turn that may be written to SSD, mark the slot so finish() writes the seed."""
        name = Store.filename(seed.key)
        if self.store.has(name):
            self.restore(i, name)
        elif persist and seed.first_turn:
            with self.slots.cond:
                if name not in self.pending:
                    self.pending.add(name); self.slots.t[i]["seed"] = seed.key

    def finish(self, i, ok):
        """End of a request on slot i. If the slot was marked, the request succeeded, the conversation may still be written
        and nobody else is using the slot, a thread saves it as the seed and frees the slot afterwards; that thread is
        returned and the caller must not free the slot. The reply is not held open by the write. Otherwise None."""
        with self.slots.cond:
            s = self.slots.t[i]
            key, s["seed"] = s["seed"], None
            if not key:
                return None
            if ok and s["persist"] and s["busy"] == 1:
                t = threading.Thread(target=self._write, args=(i, key), daemon=True, name="seed-writer")
                s["writing"] = True
                try:
                    t.start()
                    return t
                except RuntimeError:        # no thread to be had: no seed this time
                    s["writing"] = False
            self.pending.discard(Store.filename(key))
            return None

    def _write(self, i, key):
        try:
            self.save(i, key, "seed")
        finally:
            with self.slots.cond:
                self.pending.discard(Store.filename(key))
                self.slots.t[i]["writing"] = False
            self.slots.free(i)

    def wait(self, timeout):
        """Block until no seed write is running (or timeout seconds)."""
        with self.slots.cond:
            self.slots.cond.wait_for(lambda: not any(s["writing"] for s in self.slots.t.values()), timeout)
