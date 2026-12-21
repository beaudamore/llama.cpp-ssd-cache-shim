"""Seeds for new chats: key derivation (seed.py) and the write-once / restore-for-every-new-chat behaviour (seeding.py,
engine.py). No llama-server and no sockets: the engine talks to a fake upstream that records calls and writes one-byte
files into a temporary directory. Run from the repo root: python3 -B -m unittest discover -s tests"""
import os, sys, tempfile, threading, time, unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from config import Cfg
from engine import Engine
from keys import classify
from seed import seed_for
from shimlog import set_level
from store import Store

set_level("error")

SYSTEM = "You are a careful assistant. " * 200        # ~5.8k characters, over the default SEED_MIN_CHARS
MODEL = "test-model"

def body(user="hi", system=SYSTEM, tools=None, extra=()):
    msgs = ([{"role": "system", "content": system}] if system else []) + [{"role": "user", "content": user}] + list(extra)
    d = {"model": MODEL, "messages": msgs}
    if tools:
        d["tools"] = tools
    return d

class FakeUpstream:
    """fail: actions answered with a 500. gate: when set to an Event, a save blocks until the event is set."""
    def __init__(self, directory):
        self.dir, self.calls, self.fail, self.gate = directory, [], set(), None

    def slot(self, i, action, filename=None):
        self.calls.append((i, action, filename))
        if action in self.fail:
            return 500, {"error": "refused"}
        if action == "save":
            if self.gate:
                self.gate.wait(10)
            with open(os.path.join(self.dir, filename), "wb") as fh:
                fh.write(b"x")
            return 200, {"n_saved": 10, "n_written": 1}
        return 200, {"n_restored": 10}

    def of(self, action):
        return [(i, name) for i, a, name in self.calls if a == action]

class FakeOpenWebUI:
    configured = True
    def __init__(self, existing):
        self.existing = set(existing)
    def key_valid(self):
        return True
    def chat_exists(self, chat_id):
        return chat_id in self.existing

def until(cond, seconds=5):
    end = time.time() + seconds
    while not cond() and time.time() < end:
        time.sleep(0.005)
    return cond()

class SeedKeyTest(unittest.TestCase):
    def test_no_prefix_means_no_seed(self):
        self.assertIsNone(seed_for(MODEL, body(system=None), 0))
        self.assertIsNone(seed_for(MODEL, {"prompt": "raw completion"}, 0))

    def test_short_prefix_is_skipped(self):
        self.assertIsNone(seed_for(MODEL, body(system="Be brief."), 4000))
        self.assertIsNotNone(seed_for(MODEL, body(system="Be brief."), 0))

    def test_key_follows_the_prefix_not_the_user_turn(self):
        a, b = seed_for(MODEL, body("hello"), 4000), seed_for(MODEL, body("something else entirely"), 4000)
        self.assertEqual(a.key, b.key)
        self.assertTrue(a.key.startswith(MODEL + "__seed-"))

    def test_changed_prompt_tools_or_model_gives_a_new_key(self):
        base = seed_for(MODEL, body(), 4000).key
        tool = [{"type": "function", "function": {"name": "search", "parameters": {}}}]
        self.assertNotEqual(base, seed_for(MODEL, body(system=SYSTEM + "One more rule."), 4000).key)
        self.assertNotEqual(base, seed_for(MODEL, body(tools=tool), 4000).key)
        self.assertNotEqual(base, seed_for("other-model", body(), 4000).key)

    def test_tools_alone_are_a_prefix(self):
        tool = [{"type": "function", "function": {"name": "search", "description": "d" * 5000}}]
        self.assertIsNotNone(seed_for(MODEL, body(system=None, tools=tool), 4000))

    def test_first_turn(self):
        self.assertTrue(seed_for(MODEL, body(), 4000).first_turn)
        later = body(extra=[{"role": "assistant", "content": "hello"}, {"role": "user", "content": "more"}])
        self.assertFalse(seed_for(MODEL, later, 4000).first_turn)

    def test_tool_call_and_result_stay_in_the_first_turn(self):
        cont = body(extra=[{"role": "assistant", "content": "", "tool_calls": [{"id": "1"}]},
                           {"role": "tool", "tool_call_id": "1", "content": "result"}])
        self.assertTrue(seed_for(MODEL, cont, 4000).first_turn)

    def test_role_is_part_of_the_prefix(self):
        dev = {"model": MODEL, "messages": [{"role": "developer", "content": SYSTEM}, {"role": "user", "content": "hi"}]}
        seed = seed_for(MODEL, dev, 4000)
        self.assertTrue(seed.first_turn)
        self.assertNotEqual(seed.key, seed_for(MODEL, body(), 4000).key)

    def test_list_content_is_hashed_stably(self):
        parts = [{"type": "text", "text": SYSTEM}]
        a, b = seed_for(MODEL, body("one", system=parts), 4000), seed_for(MODEL, body("two", system=list(parts)), 4000)
        self.assertEqual(a.key, b.key)

class EngineSeedTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.eng = self.engine(SEED_NEW_CHATS="true")

    def engine(self, **env):
        eng = Engine(Cfg(dict({"SLOT_SAVE_DIR": self.tmp.name, "LOG_LEVEL": "error"}, **env)))
        eng.up = FakeUpstream(self.tmp.name)
        eng.set_slots(3)
        eng.model_alias = MODEL
        eng.store.load("stamp")
        return eng

    def pin(self, eng, chat_id, data=None, task=""):
        """The acquire half of a request, the way server.py drives it. Returns the slot id, held busy."""
        data = data or body()
        key, cid, source, persist = classify(eng.cfg, MODEL, {"x-openwebui-chat-id": chat_id, "x-openwebui-task": task}, data)
        return eng.acquire(key, cid, source, persist, MODEL, eng.seeder.seed(MODEL, source, data))

    def turn(self, eng, chat_id, data=None, ok=True, task=""):
        """One whole request, waiting for a seed write it started. Returns the slot id."""
        slot = self.pin(eng, chat_id, data, task)
        writer = eng.release(slot, ok)
        if writer:
            writer.join(10)
        return slot

    def seed_name(self, data=None):
        return Store.filename(seed_for(MODEL, data or body(), 4000).key)

    def test_off_by_default(self):
        eng = self.engine()
        self.turn(eng, "chat-a"); self.turn(eng, "chat-b")
        self.assertEqual(eng.up.calls, [])

    def test_first_new_chat_writes_the_seed(self):
        slot = self.turn(self.eng, "chat-a")
        self.assertEqual(self.eng.up.of("save"), [(slot, self.seed_name())])
        self.assertEqual(self.eng.up.of("restore"), [])
        entry = self.eng.store.files[self.seed_name()]
        self.assertEqual((entry["source"], entry["chat_id"]), ("seed", "chat-a"))
        s = self.eng.slots.t[slot]
        self.assertEqual((s["busy"], s["seed"], s["dirty"]), (0, None, True))   # the chat's own file is still to be written
        self.assertEqual(self.eng.seeder.pending, set())

    def test_next_new_chat_starts_from_the_seed(self):
        self.turn(self.eng, "chat-a")
        slot = self.turn(self.eng, "chat-b", body("a different opening message"))
        self.assertEqual(self.eng.up.of("restore"), [(slot, self.seed_name())])
        self.assertEqual(len(self.eng.up.of("save")), 1)                         # the seed is written once

    def test_second_turn_of_a_resident_chat_touches_nothing(self):
        self.turn(self.eng, "chat-a")
        calls = list(self.eng.up.calls)
        self.turn(self.eng, "chat-a", body(extra=[{"role": "assistant", "content": "x"}, {"role": "user", "content": "y"}]))
        self.assertEqual(self.eng.up.calls, calls)

    def test_own_file_wins_over_the_seed(self):
        self.turn(self.eng, "chat-a")
        self.eng.flush()                                                         # chat-a now has its own file
        own = Store.filename(f"{MODEL}__chat-a")
        self.assertIn(own, self.eng.store.files)
        for other in ("chat-b", "chat-c", "chat-d"):                             # push chat-a off its slot
            self.turn(self.eng, other)
        self.eng.up.calls.clear()
        slot = self.turn(self.eng, "chat-a")
        self.assertEqual(self.eng.up.of("restore"), [(slot, own)])

    def test_changed_prompt_writes_a_second_seed(self):
        self.turn(self.eng, "chat-a")
        changed = body(system=SYSTEM + "One more rule.")
        slot = self.turn(self.eng, "chat-b", changed)
        self.assertEqual(self.eng.up.of("restore"), [])
        self.assertIn((slot, self.seed_name(changed)), self.eng.up.of("save"))

    def test_failed_request_writes_no_seed(self):
        self.turn(self.eng, "chat-a", ok=False)
        self.assertEqual(self.eng.up.calls, [])
        self.assertEqual(self.eng.seeder.pending, set())
        self.turn(self.eng, "chat-b")                                            # and the next new chat still can
        self.assertEqual(len(self.eng.up.of("save")), 1)

    def test_only_a_first_turn_writes_a_seed(self):
        long_chat = body(extra=[{"role": "assistant", "content": "x"}, {"role": "user", "content": "y"}])
        self.turn(self.eng, "chat-a", long_chat)
        self.assertEqual(self.eng.up.calls, [])

    def test_temporary_chat_reads_a_seed_but_never_writes_one(self):
        self.turn(self.eng, "temporary:1")
        self.assertEqual(self.eng.up.calls, [])
        self.turn(self.eng, "chat-a")
        slot = self.turn(self.eng, "temporary:2")
        self.assertEqual(self.eng.up.of("restore"), [(slot, self.seed_name())])
        self.assertEqual(len(self.eng.up.of("save")), 1)

    def test_tasks_are_left_alone(self):
        self.turn(self.eng, "chat-a")
        self.eng.up.calls.clear()
        self.turn(self.eng, "chat-a", task="title_generation")
        self.assertEqual(self.eng.up.calls, [])

    def test_two_new_chats_at_once_write_one_seed(self):
        eng = self.eng
        slots = [self.pin(eng, cid) for cid in ("chat-a", "chat-b")]
        self.assertEqual([eng.slots.t[i]["seed"] is not None for i in slots], [True, False])
        for i in slots:
            writer = eng.release(i, True)
            if writer:
                writer.join(10)
        self.assertEqual(len(eng.up.of("save")), 1)
        self.assertEqual([eng.slots.t[i]["busy"] for i in slots], [0, 0])

    def test_seed_is_not_written_while_another_request_shares_the_slot(self):
        eng = self.eng
        slot = self.pin(eng, "chat-a")
        self.assertEqual(self.pin(eng, "chat-a"), slot)
        self.assertIsNone(eng.release(slot, True))
        self.assertIsNone(eng.release(slot, True))
        self.assertEqual(eng.up.calls, [])
        self.assertEqual((eng.slots.t[slot]["busy"], eng.seeder.pending), (0, set()))

    def test_failed_request_sharing_the_slot_writes_no_seed(self):
        eng = self.eng
        slot = self.pin(eng, "chat-a"); self.pin(eng, "chat-a")
        self.assertIsNone(eng.release(slot, False))
        self.assertIsNone(eng.release(slot, True))
        self.assertEqual(eng.up.calls, [])
        self.assertEqual((eng.slots.t[slot]["busy"], eng.seeder.pending), (0, set()))

    def test_rejected_seed_save_frees_the_slot_and_the_name(self):
        self.eng.up.fail.add("save")
        slot = self.turn(self.eng, "chat-a")
        s = self.eng.slots.t[slot]
        self.assertEqual((s["busy"], s["writing"], self.eng.seeder.pending), (0, False, set()))
        self.assertNotIn(self.seed_name(), self.eng.store.files)
        self.eng.up.fail.clear()
        self.turn(self.eng, "chat-b")                                            # the next new chat writes it
        self.assertIn(self.seed_name(), self.eng.store.files)

    def test_rejected_seed_restore_drops_the_seed(self):
        self.turn(self.eng, "chat-a")
        self.eng.up.fail.add("restore")
        slot = self.turn(self.eng, "chat-b")
        self.assertNotIn(self.seed_name(), self.eng.store.files)
        self.assertEqual(self.eng.slots.t[slot]["busy"], 0)

    def test_same_chat_waits_for_its_seed_write(self):
        eng = self.eng
        eng.up.gate = threading.Event()
        slot = self.pin(eng, "chat-a")
        writer = eng.release(slot, True)                                         # seed save now blocked in the fake
        self.assertTrue(until(lambda: eng.up.of("save")))
        got = []
        follow_up = threading.Thread(target=lambda: got.append(self.pin(eng, "chat-a")))
        follow_up.start()
        time.sleep(0.1)
        self.assertEqual((got, eng.slots.t[slot]["busy"]), ([], 1))               # held out of the slot mid-save
        eng.up.gate.set(); writer.join(10); follow_up.join(10)
        self.assertEqual((got, eng.slots.t[slot]["busy"]), ([slot], 1))
        eng.release(slot, True)

    def test_flush_waits_for_a_seed_write_and_saves_the_chat(self):
        eng = self.eng
        eng.up.gate = threading.Event()
        slot = self.pin(eng, "chat-a")
        writer = eng.release(slot, True)
        self.assertTrue(until(lambda: eng.up.of("save")))
        threading.Timer(0.1, eng.up.gate.set).start()
        self.assertEqual(eng.flush(), 1)
        writer.join(10)
        self.assertEqual([name for _, name in eng.up.of("save")], [self.seed_name(), Store.filename(f"{MODEL}__chat-a")])

    def test_clients_without_a_chat_id_seed_too(self):
        eng = self.eng
        for opening in ("first opening", "second opening"):
            data = body(opening)
            key, cid, source, persist = classify(eng.cfg, MODEL, {}, data)
            slot = eng.acquire(key, cid, source, persist, MODEL, eng.seeder.seed(MODEL, source, data))
            writer = eng.release(slot, True)
            if writer:
                writer.join(10)
        self.assertIsNone(eng.store.files[self.seed_name()]["chat_id"])
        eng.openwebui = FakeOpenWebUI(set())                                     # no chat id: the sweep cannot ask about it
        self.assertEqual(eng.reconcile(), [])
        self.assertEqual(eng.up.of("restore"), [(slot, self.seed_name())])

    def test_deleting_the_source_chat_deletes_its_seed(self):
        self.turn(self.eng, "chat-a")
        self.eng.openwebui = FakeOpenWebUI({"chat-a"})
        self.assertEqual(self.eng.reconcile(), [])
        self.eng.openwebui = FakeOpenWebUI(set())
        self.assertEqual(self.eng.reconcile(), [self.seed_name()])
        self.eng.up.calls.clear()
        self.turn(self.eng, "chat-b")                                            # the next new chat writes a fresh one
        self.assertEqual([name for _, name in self.eng.up.of("save")], [self.seed_name()])

    def test_no_thread_for_the_seed_write_frees_the_slot(self):
        eng = self.eng
        slot = self.pin(eng, "chat-a")
        with mock.patch.object(threading.Thread, "start", side_effect=RuntimeError("can't start new thread")):
            self.assertIsNone(eng.release(slot, True))
        s = eng.slots.t[slot]
        self.assertEqual((eng.up.calls, eng.seeder.pending, s["busy"], s["writing"]), ([], set(), 0, False))

    def test_slot_turned_non_persistent_mid_request_writes_no_seed(self):
        eng = self.eng
        slot = self.pin(eng, "chat-a")
        eng.slots.t[slot]["persist"] = False
        self.assertIsNone(eng.release(slot, True))
        self.assertEqual((eng.up.calls, eng.seeder.pending, eng.slots.t[slot]["busy"]), ([], set(), 0))

    def test_seed_survives_a_sweep_and_ages_out(self):
        self.turn(self.eng, "chat-a")
        name = self.seed_name()
        self.assertEqual(self.eng.reconcile(), [])
        self.eng.store.files[name]["last_used"] = 0
        self.assertEqual(self.eng.reconcile(), [name])

if __name__ == "__main__":
    unittest.main()
