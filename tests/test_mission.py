import unittest
from datetime import datetime
from pathlib import Path
from tempfile import TemporaryDirectory
import json

from trail import index, mission
from trail.pricing import price_call
from test_index import codex, native, moment, receipt


class MissionReceipts(unittest.TestCase):
    def setUp(self):
        root = TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.home = Path(root.name).resolve()
        self.db = index.open_db(self.home / "trail.db")
        self.addCleanup(self.db.close)
        self.started = int(datetime.fromisoformat(moment(0).replace("Z","+00:00")).timestamp())

    def write(self, name, rows):
        path = self.home / (name+".jsonl")
        path.write_text("".join(json.dumps(row)+"\n" for row in rows))
        return {"harness":"codex","id":name,"path":str(path)}

    def cost(self, *sources, start=None):
        result = mission.receipt(self.db, {"sources":sources and list(sources), "started_at_secs":self.started if start is None else start})
        self.db.commit()
        return result["microfuel"]

    def test_only_own_work_once_across_rotations_and_unpriced_or_mismatched_receipts(self):
        a=self.write("one",native("one"))
        b=self.write("two",native("two"))
        unrelated=self.write("other",native("other"))
        index.sync_file(self.db,"codex",Path(unrelated["path"]))
        cost=self.cost(a)
        self.assertGreater(cost,0)
        self.assertEqual(self.cost(a,a,b),cost*2)
        self.assertIsNone(self.cost(dict(a,id="other")))
        self.assertIsNone(self.cost(a,start=self.started+10))
        rows=native("three")
        rows[7]["payload"]["model"]="unpriced-model"
        self.assertIsNone(self.cost(a,self.write("three",rows)))

    def test_delegated_work_waits_for_correlated_worker(self):
        parent_rows=native("parent")
        parent_rows[4]["payload"]["name"]="spawn_agent"
        parent=self.write("parent",parent_rows)
        self.assertIsNone(self.cost(parent))
        worker=self.write("worker",[
            codex("session_meta",dict(id="worker",parent_thread_id="parent",thread_source="subagent"),1),
            codex("event_msg",dict(type="thread_settings_applied",thread_id="worker"),2),
            receipt("worker","turn","rw",3),
            codex("event_msg",dict(type="task_complete",turn_id="turn"),5),
        ])
        index.sync_file(self.db,"codex",Path(worker["path"]))
        result=self.cost(parent)
        self.assertEqual(result,sum(price_call(r) for r in self.db.execute("SELECT * FROM trail_usage")))

    def test_replaced_worker_and_inactive_root_never_settle_old_usage(self):
        rows=native("one")
        rows[4]["payload"]["name"]="spawn_agent"
        a=self.write("one",rows)
        worker_rows=[
            codex("session_meta",dict(id="agent",thread_source="subagent",
                  source={"subagent":{"thread_spawn":{"parent_thread_id":"one"}}}),1),
            codex("event_msg",dict(type="thread_settings_applied",thread_id="agent"),2),
            receipt("agent","turn","worker-r",3),
            codex("event_msg",dict(type="task_complete",turn_id="turn"),5),
        ]
        self.write("agent",worker_rows)
        initial=self.cost(a)
        self.assertGreater(initial,0)
        worker_rows[2]["payload"]["usage"]["output_tokens"] += 9000
        self.write("agent",worker_rows)
        self.assertGreater(self.cost(a),initial)
        worker_rows[2]["payload"]["model"]="new-model-without-rates"
        self.write("agent",worker_rows)
        self.assertIsNone(self.cost(a))
        copy=self.write("copy",rows+[codex("event_msg",dict(type="task_complete",turn_id="turn"),9)])
        index.sync_file(self.db,"codex",Path(copy["path"]))
        self.assertIsNone(self.cost(a))

    def test_native_agy_and_cli_input_validation(self):
        import subprocess
        import sys
        path=self.home/"brain"/"abc"/".system_generated"/"logs"/"transcript.jsonl"
        path.parent.mkdir(parents=True)
        path.write_text("\n".join(map(json.dumps,[
            {"type":"USER_INPUT","step_index":1,"created_at":moment(1),"content":"<USER_REQUEST>listen</USER_REQUEST>"},
            {"type":"PLANNER_RESPONSE","source":"MODEL","step_index":2,"created_at":moment(2),
             "model":"gemini-4-neon","input_tokens":42,"cache_read_tokens":0,"output_tokens":6,
             "phase":"final_answer","content":"done"},
        ]))+"\n")
        manifest={"started_at_secs":self.started,"sources":[{"id":"abc","path":str(path),"harness":"antigravity"}]}
        exe=[sys.executable,"-m","trail","--db",str(self.home/"cli.db"),"mission-receipt"]
        good=subprocess.run(exe,input=json.dumps(manifest),text=True,capture_output=True,check=True)
        self.assertGreater(json.loads(good.stdout)["microfuel"],0)
        for invalid in [[], {"sources":["unexpected"],"started_at_secs":12}, {"sources":[]}, "x"*140000]:
            bad=subprocess.run(exe,input=json.dumps(invalid),text=True,capture_output=True)
            self.assertNotEqual(bad.returncode,0)
            self.assertNotIn("Traceback",bad.stderr)
