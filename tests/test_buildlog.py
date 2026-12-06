"""Publication boundaries use synthetic records across a shared account/session."""
import json
import sqlite3
import unittest

from trail.buildlog import FORMAT, SCOPE, scoped_export
from trail.pricing import BASIS


SESSION = "codex:" + "a" * 24
EVENT = {"id": SESSION + ":1000:2", "provider": "codex", "sessionKey": SESSION,
         "startMs": 1000, "endMs": 3000}


class BuildlogTests(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.db.executescript("""
            CREATE TABLE trail_exchanges (id,session_id,session_key,harness,kind,parent_session,native_turn,started);
            CREATE TABLE trail_usage (exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,
                                      provider,root_turn,method);
            CREATE TABLE trail_tools (exchange_id,tool_id,name,started,ended,status);
        """)
        self.db.executemany("INSERT INTO trail_exchanges VALUES (?,?,?,?,?,?,?,?)", [
            ("e","full",SESSION,"codex","parent",None,"root",1.0),
            ("other","full",SESSION,"codex","parent",None,"other",5.0),
            ("worker","worker","worker","codex","worker","full","child",1.5),
            ("unrelated","unrelated","unrelated","codex","worker","elsewhere","child",1.5)])
        self.db.executemany("INSERT INTO trail_usage VALUES (?,?,?,?,?,?,?,?,?,?,?)", [
            ("e","one","unknown",2,5,2,1,7,"openai","root","receipt"),
            ("e","late","unknown",4,100,0,0,1,"openai","root","receipt"),
            ("other","wrong","unknown",6,100,1,1,1,"openai","other","receipt"),
            ("worker","two","unknown",2,3,2,0,1,"openai","root","receipt"),
            ("worker","wrong","unknown",2,100,0,0,1,"openai","other","receipt"),
            ("unrelated","wrong","unknown",2,100,0,0,1,"openai","root","receipt")])
        self.db.executemany("INSERT INTO trail_tools VALUES (?,?,?,?,?,?)", [
            ("e","tool1","sensitive_tool",1.25,1.75,"ok"),
            ("e","tool2","sensitive_tool",2,None,"unknown"),
            ("e","tool3","sensitive_tool",4,4.5,"ok")])
        for column in ("cache_write_1h", "cache_write_12h"):
            self.db.execute("ALTER TABLE trail_usage ADD COLUMN " + column)
        self.scope = {"schema":SCOPE, "eventsSha256":"2"*64, "events":[EVENT]}

    def tearDown(self):
        self.db.close()

    def test_admits_only_exact_matches_and_preserves_unknown_pricing(self):
        result = scoped_export(self.db,self.scope)
        self.assertEqual(result, {"schema":FORMAT,"basis":BASIS,"eventsSha256":"2"*64,"receipts":[
            dict(promptId=EVENT["id"],calls=2,workerCalls=1,pricedCalls=0,microfuel=None,toolCalls=2,
                 timedTools=1,toolMs=500,tokenRecords=2,inputTokens=13,cachedInputTokens=4,outputTokens=8)]})
        self.assertNotIn("sensitive", json.dumps(result))

    def test_rejects_duplicate_boundaries_and_ambiguous_sources(self):
        self.scope["events"] = [EVENT,dict(EVENT)]
        with self.assertRaises(ValueError):
            scoped_export(self.db,self.scope)
        self.scope["events"] = [EVENT]
        self.db.execute("INSERT INTO trail_exchanges VALUES ('dup','different',?,'codex','parent',NULL,'r',1)",(SESSION,))
        with self.assertRaises(ValueError):
            scoped_export(self.db,self.scope)

    def test_unrecognized_fields_and_extraneous_text_are_rejected(self):
        for event in (dict(EVENT, text="private"), dict(EVENT, id="private")):
            with self.subTest(event=event), self.assertRaises(ValueError):
                scoped_export(self.db,dict(self.scope,events=[event]))

    def test_worker_root_shared_with_an_unpublished_turn_is_unassigned(self):
        self.db.execute("UPDATE trail_exchanges SET native_turn='root' WHERE id='other'")
        row = scoped_export(self.db,self.scope)["receipts"][0]
        self.assertEqual((row["calls"],row["workerCalls"]),(1,0))

    def test_admission_checks_project_and_completion_and_emits_only_safe_fields(self):
        eid = "e_" + "a"*24
        for column in ("project","status","words","chars","ended"):
            self.db.execute("ALTER TABLE trail_exchanges ADD COLUMN " + column)
        self.db.execute("UPDATE trail_exchanges SET id=?,project='vapor',status='completed',words=2,chars=10,ended=3 WHERE id='e'", (eid,))
        self.db.execute("UPDATE trail_tools SET exchange_id=? WHERE exchange_id='e'", (eid,))
        scope = dict(schema="vapor-trail.buildlog.admission.v1",project="vapor",exchangeIds=[eid])
        row = scoped_export(self.db,scope)["events"][0]
        self.assertEqual(row,dict(id=SESSION+":1000",provider="codex",sessionKey=SESSION,startMs=1000,
                                  endMs=3000,words=2,chars=10,toolCalls=2))
        with self.assertRaises(ValueError):
            scoped_export(self.db,dict(scope,project="another"))
        self.db.execute("UPDATE trail_exchanges SET status='running' WHERE id=?",(eid,))
        with self.assertRaises(ValueError):
            scoped_export(self.db,scope)

    def test_missing_source_has_no_receipt(self):
        self.db.execute("DELETE FROM trail_exchanges")
        self.assertEqual(scoped_export(self.db,self.scope)["receipts"], [])
