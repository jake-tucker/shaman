"""Tests for scripts/migrate-subsessions.py.

Run from the repository root on any platform:

    python3 -m unittest scripts/test_migrate_subsessions.py

Every database these tests migrate is built from the server's own Diesel
migrations under `migrations/`, in WAL mode as the server keeps it, so the
script is held to the schema the server actually writes. A pre-upgrade
database applies every migration before the structural one that removes
subsessions (`REMOVES_SUBSESSIONS`); a post-upgrade one applies them all, that
one and any after it included. Rows are written in the JSON shapes
`src/storage/rows.rs` stores.
"""

from __future__ import annotations

import ast
import contextlib
import importlib.util
import io
import json
import os
import sqlite3
import stat
import subprocess
import sys
import tempfile
import threading
import unittest
import uuid
from pathlib import Path, PurePosixPath, PureWindowsPath

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "migrate-subsessions.py"
MIGRATIONS = HERE.parent / "migrations"
# The version of the structural migration that drops `sessions.begun_by` and
# `sidekick_acts` and adds `sessions.remote_parent`: a database the server
# wrote before it has not run it, and one the server migrated since has.
REMOVES_SUBSESSIONS = "20261204000000"


def load_script():
    spec = importlib.util.spec_from_file_location("migrate_subsessions", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


migrate = load_script()

IS_WINDOWS = sys.platform == "win32"


def setUpModule():
    # The script itself asks no such thing of SQLite; its tests' databases do.
    if sqlite3.sqlite_version_info < (3, 35, 0):
        raise RuntimeError(
            "these tests build databases from Shaman's migrations, some of which drop a column, so they "
            f"need SQLite 3.35 or later; this Python has SQLite {sqlite3.sqlite_version}"
        )


def new_id() -> str:
    return str(uuid.uuid4())


def sidekick_author(session_id: str, title: str = "Sidekick") -> dict:
    return {"kind": "sidekick", "session_id": session_id, "title": title}


def peer_author(peer: str = "studio") -> dict:
    return {"kind": "peer_sidekick", "peer": peer, "fingerprint": "ab:cd"}


def selection(model: str) -> dict:
    return {"provider": "claude", "model": model, "options": []}


def compact(value) -> str:
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False)


def dump(path: Path) -> list:
    """Every row and every piece of schema in the database at `path`."""
    connection = sqlite3.connect(str(path))
    try:
        return list(connection.iterdump())
    finally:
        connection.close()


class Store:
    """A Shaman database built from the real Diesel migrations, in WAL mode
    as the server always keeps it.

    `schema` is "pre-upgrade" for a database the current server wrote, or
    "post-upgrade" for one the server that drops subsessions has migrated.
    """

    def __init__(self, path: Path, schema: str = "pre-upgrade"):
        self.path = path
        self.schema = schema
        connection = sqlite3.connect(str(path))
        try:
            connection.execute("PRAGMA journal_mode = WAL")
            connection.execute(
                "CREATE TABLE __diesel_schema_migrations ("
                "version VARCHAR(50) PRIMARY KEY NOT NULL, "
                "run_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP)"
            )
            for migration in sorted(MIGRATIONS.iterdir()):
                up = migration / "up.sql"
                if not up.is_file():
                    continue
                version = migration.name.split("_", 1)[0]
                if schema == "pre-upgrade" and version >= REMOVES_SUBSESSIONS:
                    continue
                connection.executescript(up.read_text(encoding="utf-8"))
                connection.execute(
                    "INSERT INTO __diesel_schema_migrations (version) VALUES (?)",
                    (version,),
                )
            connection.commit()
        finally:
            connection.close()
        self._row_orders: dict = {}
        self._transcript_orders: dict = {}

    # -- writing ---------------------------------------------------------

    def _execute(self, sql: str, parameters=()):
        connection = sqlite3.connect(str(self.path))
        try:
            connection.execute(sql, parameters)
            connection.commit()
        finally:
            connection.close()

    def _next(self, counters: dict, key) -> int:
        value = counters.get(key, 0)
        counters[key] = value + 1
        return value

    def session(
        self,
        title: str = "A session",
        *,
        created_at: int = 1_000,
        parent: str | None = None,
        begun_by: dict | None = None,
        brokered: bool = False,
        settled_at: int | None = None,
        icon: str | None = None,
        model: str | None = "sonnet",
        remote_parent: dict | None = None,
    ) -> str:
        session_id = new_id()
        columns = {
            "id": session_id,
            "title": title,
            "created_at": created_at,
            "updated_at": created_at + 1,
            "workspace": compact(
                {
                    "workspace": {"id": "w1", "path": "/work/repo"},
                    "checkout": None,
                    "execution_directory": {"path": "/work/repo"},
                    "approval_posture": {"value": "ask", "pinned": True},
                }
            ),
            "agent_selection": compact(selection(model)) if model else None,
            "agent_selection_availability": '"available"',
            "status": '"idle"',
            "settled_at": settled_at,
            "parent_session_id": parent,
            "icon": icon,
            "brokered": 1 if brokered else 0,
        }
        if begun_by is not None:
            columns["begun_by"] = compact(begun_by)
        if remote_parent is not None:
            columns["remote_parent"] = compact(remote_parent)
        names = ", ".join(columns)
        marks = ", ".join("?" for _ in columns)
        self._execute(f"INSERT INTO sessions ({names}) VALUES ({marks})", tuple(columns.values()))
        return session_id

    def turn(
        self,
        session_id: str,
        *,
        status: str = "completed",
        started_at: int | None = 2_000,
        settled_at: int | None = 3_000,
        model: str | None = "sonnet",
        prompt_id: str | None = None,
    ) -> str:
        turn_id = new_id()
        payload = {
            "agent": {"agent": "a1", "selection": selection(model)} if model else None,
            "status": status,
            "started_at": started_at,
            "settled_at": settled_at,
            "last_output_at": None,
            "usage": None,
            "cost": None,
            "cost_basis": None,
            "cost_details": None,
        }
        self._execute(
            "INSERT INTO turns (id, session_id, prompt_id, row_order, payload) VALUES (?, ?, ?, ?, ?)",
            (turn_id, session_id, prompt_id, self._next(self._row_orders, ("turns", session_id)), compact(payload)),
        )
        return turn_id

    def prompt(self, session_id: str, text: str = "Do it", author: dict | None = None) -> str:
        prompt_id = new_id()
        payload = {
            "text": text,
            "skill_invocations": [],
            "delivery": "queue",
            "status": "delivered",
        }
        if author:
            payload["author"] = author
        order = self._next(self._row_orders, ("prompts", session_id))
        self._execute(
            "INSERT INTO prompts (id, session_id, row_order, admission_order, payload) VALUES (?, ?, ?, ?, ?)",
            (prompt_id, session_id, order, order + 1, compact(payload)),
        )
        return prompt_id

    def message(
        self,
        session_id: str,
        turn_id: str,
        content: str = "Hello",
        *,
        role="user",
        author: dict | None = None,
        attachments: list | None = None,
        skill_invocations: list | None = None,
    ) -> str:
        message_id = new_id()
        payload = {
            "role": role,
            "status": "completed",
            "content": content,
            "skill_invocations": skill_invocations or [],
        }
        if attachments:
            payload["attachments"] = attachments
        payload["truncated"] = False
        if author:
            payload["author"] = author
        self._execute(
            "INSERT INTO messages (id, session_id, turn_id, row_order, transcript_order, payload) "
            "VALUES (?, ?, ?, ?, ?, ?)",
            (
                message_id,
                session_id,
                turn_id,
                self._next(self._row_orders, ("messages", session_id)),
                self._next(self._transcript_orders, session_id),
                compact(payload),
            ),
        )
        return message_id

    def activity(self, session_id: str, turn_id: str | None, payload: dict) -> str:
        activity_id = new_id()
        self._execute(
            "INSERT INTO activities (id, session_id, turn_id, row_order, transcript_order, payload) "
            "VALUES (?, ?, ?, ?, ?, ?)",
            (
                activity_id,
                session_id,
                turn_id,
                self._next(self._row_orders, ("activities", session_id)),
                self._next(self._transcript_orders, session_id),
                compact(payload),
            ),
        )
        return activity_id

    def subsession_row(
        self,
        sidekick_id: str,
        turn_id: str,
        target: str,
        *,
        title: str = "Fix the build",
        prompt: str = "Please fix the build",
        origin: str | None = None,
    ) -> str:
        payload = {"kind": "subsession", "session_id": target}
        if origin:
            payload["origin"] = origin
            payload["origin_fingerprint"] = "ab:cd"
        payload["title"] = title
        payload["prompt"] = prompt
        return self.activity(sidekick_id, turn_id, payload)

    def sidekick_act(self, sidekick_id: str, session_id: str, origin: str = "") -> None:
        self._execute(
            "INSERT INTO sidekick_acts (sidekick_session_id, origin, session_id, acted_at) VALUES (?, ?, ?, ?)",
            (sidekick_id, origin, session_id, 5),
        )

    def attach(self, session_id: str) -> str:
        attachment_id = new_id()
        self._execute(
            "INSERT INTO attachments (id, mime_type, byte_length, created_at, referenced_at, bytes) "
            "VALUES (?, 'image/png', 1, 1, 1, x'00')",
            (attachment_id,),
        )
        self._execute(
            "INSERT INTO session_attachments (session_id, attachment_id) VALUES (?, ?)",
            (session_id, attachment_id),
        )
        return attachment_id

    # -- reading ---------------------------------------------------------

    def query(self, sql: str, parameters=()) -> list:
        connection = sqlite3.connect(str(self.path))
        connection.row_factory = sqlite3.Row
        try:
            return [dict(row) for row in connection.execute(sql, parameters)]
        finally:
            connection.close()

    def session_row(self, session_id: str) -> dict:
        (row,) = self.query("SELECT * FROM sessions WHERE id = ?", (session_id,))
        return row

    def activities(self, session_id: str) -> list:
        rows = self.query("SELECT * FROM activities WHERE session_id = ? ORDER BY row_order", (session_id,))
        for row in rows:
            row["payload"] = json.loads(row["payload"])
        return rows

    def activity_payload(self, activity_id: str) -> dict:
        (row,) = self.query("SELECT payload FROM activities WHERE id = ?", (activity_id,))
        return json.loads(row["payload"])

    def message_payload(self, message_id: str) -> dict:
        (row,) = self.query("SELECT payload FROM messages WHERE id = ?", (message_id,))
        return json.loads(row["payload"])

    def dump(self) -> list:
        return dump(self.path)

    def close_cleanly(self) -> None:
        """Leaves the database as a server closing it cleanly does where SQLite
        removes its WAL files: everything in the one file, nothing beside it."""
        connection = sqlite3.connect(str(self.path))
        try:
            connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        finally:
            connection.close()
        for suffix in ("-wal", "-shm"):
            sidecar = self.path.with_name(self.path.name + suffix)
            if sidecar.exists():
                sidecar.unlink()
        assert os.listdir(self.path.parent) == [self.path.name], os.listdir(self.path.parent)

    def schema_and_migrations(self) -> tuple:
        return (
            self.query("SELECT type, name, sql FROM sqlite_master ORDER BY name"),
            self.query("SELECT version FROM __diesel_schema_migrations ORDER BY version"),
        )


class Workspace(unittest.TestCase):
    """A scratch home holding Shaman's data, state and config roots, named to
    the script through the environment as a user's own would be."""

    def setUp(self):
        self._scratch = tempfile.TemporaryDirectory()
        self.root = Path(self._scratch.name)
        self.data = self.root / "data"
        self.state = self.root / "state"
        self.config = self.root / "config"
        for directory in (self.data, self.state, self.config):
            directory.mkdir()
        self.environ = {
            "SHAMAN_DATA_DIR": str(self.data),
            "SHAMAN_STATE_DIR": str(self.state),
            "SHAMAN_CONFIG_DIR": str(self.config),
            "HOME": str(self.root),
            "USERPROFILE": str(self.root),
        }
        self._held = []

    def tearDown(self):
        for handle in self._held:
            handle.close()
        self._scratch.cleanup()

    def data_dir(self, channel: str = "release") -> Path:
        return self.data if channel == "release" else self.data / channel

    def state_dir(self, channel: str = "release") -> Path:
        directory = self.state if channel == "release" else self.state / channel
        directory.mkdir(parents=True, exist_ok=True)
        return directory

    def store(self, channel: str = "release", schema: str = "pre-upgrade") -> Store:
        self.data_dir(channel).mkdir(parents=True, exist_ok=True)
        self.state_dir(channel)
        return Store(self.data_dir(channel) / "shaman.db", schema)

    def pending_store(self, channel: str = "release") -> Store:
        """A channel's database holding one subsession still to migrate."""
        store = self.store(channel)
        sidekick = store.session("Sidekick")
        store.subsession_row(sidekick, store.turn(sidekick), store.session("Sub", begun_by=sidekick_author(sidekick)))
        return store

    def run_script(self, *argv: str, environ: dict | None = None, server_wait: float = 0.05) -> tuple:
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = migrate.main(list(argv), environ=dict(self.environ, **(environ or {})), server_wait=server_wait)
        return code, out.getvalue(), err.getvalue()

    def migrated(self, *argv: str, environ: dict | None = None, server_wait: float = 0.05) -> str:
        code, out, err = self.run_script(*argv, environ=environ, server_wait=server_wait)
        self.assertEqual(code, 0, f"stdout:\n{out}\nstderr:\n{err}")
        return out

    def backups(self, directory: Path) -> list:
        return sorted(path.name for path in directory.iterdir() if ".bak-" in path.name)

    def hold_lock(self, channel: str = "release"):
        """Holds the channel's election lock as a running server would, until
        `let_go` is called with what this answers."""
        handle = open(self.state_dir(channel) / "server.lock", "a+b")
        handle.seek(0)
        if IS_WINDOWS:
            import msvcrt

            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        self._held.append(handle)
        return handle

    def let_go(self, handle) -> None:
        if IS_WINDOWS:
            import msvcrt

            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        handle.close()

    def write_runtime(self, pid: int, channel: str = "release") -> None:
        (self.state_dir(channel) / "runtime.json").write_text(
            json.dumps(
                {
                    "base_url": "http://127.0.0.1:1",
                    "token": "t",
                    "instance_id": new_id(),
                    "pid": pid,
                    "protocol_version": 133,
                    "build_identity": "b",
                }
            ),
            encoding="utf-8",
        )

    def listing(self, *directories: Path) -> list:
        return [sorted(os.listdir(directory)) for directory in directories]

    def write_config(self, text: str, name: str = "shaman.jsonc") -> Path:
        path = self.config / name
        path.write_bytes(text.encode("utf-8"))
        return path


HIDING_CONFIG = """{
  // Pinned by hand.
  "theme": "dark",
  "sidekick": {
    "hideSubsessions": true
  }
}
"""

CLEANED_CONFIG = """{
  // Pinned by hand.
  "theme": "dark"
}
"""


class PreUpgradeConversion(Workspace):
    """A database the current server wrote: subsessions named by `begun_by`."""

    def sidekick_with_subsession(self, store: Store, **subsession_row):
        sidekick = store.session("Sidekick")
        sidekick_turn = store.turn(sidekick)
        subsession = store.session(
            "Fix the build",
            created_at=1_500,
            begun_by=sidekick_author(sidekick),
            settled_at=9_000,
            icon="wrench",
        )
        row = store.subsession_row(sidekick, sidekick_turn, subsession, **subsession_row)
        return sidekick, sidekick_turn, subsession, row

    def test_an_intact_local_subsession_becomes_a_brokered_subagent_of_its_sidekick(self):
        store = self.store()
        sidekick, sidekick_turn, subsession, row = self.sidekick_with_subsession(store)
        store.turn(subsession, status="completed", started_at=2_000, settled_at=5_000, model="opus")
        # A Turn that settled before it started, or never settled, adds no time.
        store.turn(subsession, status="completed", started_at=6_000, settled_at=5_500, model="opus")
        store.turn(subsession, status="completed", started_at=6_000, settled_at=None, model="opus")
        store.turn(subsession, status="interrupted", started_at=7_000, settled_at=7_250, model="haiku")
        before = store.session_row(subsession)

        self.migrated()

        after = store.session_row(subsession)
        self.assertEqual(after["parent_session_id"], sidekick)
        self.assertEqual(after["brokered"], 1)
        self.assertIsNone(after["begun_by"])
        self.assertIsNone(after["settled_at"])
        self.assertIsNone(after["icon"])
        for kept in ("title", "workspace", "created_at", "updated_at", "agent_selection", "revision"):
            self.assertEqual(after[kept], before[kept], kept)
        (activity,) = store.activities(sidekick)
        self.assertEqual(activity["id"], row)
        self.assertEqual(activity["turn_id"], sidekick_turn)
        self.assertEqual(
            activity["payload"],
            {
                "kind": "subagent",
                "status": "interrupted",
                "name": "Subagent",
                "description": "Fix the build",
                "model": "haiku",
                "session_id": subsession,
                "brokered": True,
                "duration_ms": 3_250,
                "delegated_at": 1_500,
            },
        )

    def test_a_subagent_row_takes_its_status_from_the_latest_turn(self):
        cases = [
            (["completed"], "completed"),
            (["completed", "failed"], "failed"),
            (["failed", "interrupted"], "interrupted"),
            (["completed", "active"], "failed"),
            ([], "completed"),
        ]
        for index, (turns, expected) in enumerate(cases):
            with self.subTest(turns=turns):
                store = Store(self.root / f"status-{index}.db")
                sidekick, _, subsession, row = self.sidekick_with_subsession(store)
                for status in turns:
                    store.turn(subsession, status=status)
                self.migrated("--db", str(store.path))
                self.assertEqual(store.activity_payload(row)["status"], expected)

    def test_a_subagent_row_with_no_timed_turn_has_no_duration(self):
        store = self.store()
        _, _, subsession, row = self.sidekick_with_subsession(store)
        store.turn(subsession, started_at=None, settled_at=None)

        self.migrated()

        self.assertIsNone(store.activity_payload(row)["duration_ms"])

    def test_a_subagent_rows_description_falls_back_from_title_to_prompt(self):
        cases = [
            ({"title": "Row title"}, "Session title", "Row title"),
            ({"title": ""}, "Session title", "Session title"),
            ({"title": "", "prompt": "\n  \n  First line\nSecond"}, "", "First line"),
            ({"title": "", "prompt": "  "}, "", "Subagent"),
        ]
        for index, (row_fields, session_title, expected) in enumerate(cases):
            with self.subTest(expected=expected):
                store = Store(self.root / f"description-{index}.db")
                sidekick = store.session("Sidekick")
                turn = store.turn(sidekick)
                subsession = store.session(session_title, begun_by=sidekick_author(sidekick))
                row = store.subsession_row(sidekick, turn, subsession, **row_fields)
                self.migrated("--db", str(store.path))
                self.assertEqual(store.activity_payload(row)["description"], expected)

    def test_a_subagent_rows_model_falls_back_to_the_sessions_selection(self):
        store = self.store()
        sidekick = store.session("Sidekick")
        turn = store.turn(sidekick)
        selected = store.session("Selected", begun_by=sidekick_author(sidekick), model="gpt-5")
        store.turn(selected, model=None)
        unselected = store.session("Unselected", begun_by=sidekick_author(sidekick), model=None)
        selected_row = store.subsession_row(sidekick, turn, selected)
        unselected_row = store.subsession_row(sidekick, turn, unselected)

        self.migrated()

        self.assertEqual(store.activity_payload(selected_row)["model"], "gpt-5")
        self.assertIsNone(store.activity_payload(unselected_row)["model"])

    def test_the_sidekicks_messages_become_delegations_and_every_other_message_stays(self):
        store = self.store()
        sidekick, _, subsession, _ = self.sidekick_with_subsession(store)
        other_sidekick = store.session("Another sidekick")
        turn = store.turn(subsession)
        delegated = store.message(subsession, turn, "Fix the build", author=sidekick_author(sidekick))
        attachment = store.attach(subsession)
        user_payload = {
            "role": "user",
            "status": "completed",
            "content": "Also look at /lint",
            "skill_invocations": [
                {"skill_id": "lint", "name": "lint", "scope": None, "span": {"start": 13, "end": 18}}
            ],
            "attachments": [{"attachment_id": attachment, "name": "shot.png"}],
            "truncated": False,
        }
        users = store.message(
            subsession,
            turn,
            user_payload["content"],
            attachments=user_payload["attachments"],
            skill_invocations=user_payload["skill_invocations"],
        )
        others = store.message(subsession, turn, "From elsewhere", author=sidekick_author(other_sidekick))
        peers = store.message(subsession, turn, "From a peer", author=peer_author())
        agents = store.message(subsession, turn, "Done", role="agent")
        untouched = {
            message_id: store.message_payload(message_id) for message_id in (users, others, peers, agents)
        }

        self.migrated()

        self.assertEqual(
            store.message_payload(delegated),
            {
                "role": {"delegation": {"session_id": sidekick, "name": None}},
                "status": "completed",
                "content": "Fix the build",
                "skill_invocations": [],
                "truncated": False,
            },
        )
        self.assertEqual(store.message_payload(users), user_payload)
        for message_id, payload in untouched.items():
            self.assertEqual(store.message_payload(message_id), payload)
        self.assertEqual(
            store.query("SELECT attachment_id FROM session_attachments WHERE session_id = ?", (subsession,)),
            [{"attachment_id": attachment}],
        )

    def test_the_subsessions_prompts_go_and_its_turns_name_none(self):
        store = self.store()
        sidekick, sidekick_turn, subsession, _ = self.sidekick_with_subsession(store)
        prompt = store.prompt(subsession, author=sidekick_author(sidekick))
        store.prompt(subsession)
        store.turn(subsession, prompt_id=prompt)
        sidekick_prompt = store.prompt(sidekick)

        self.migrated()

        self.assertEqual(store.query("SELECT id FROM prompts WHERE session_id = ?", (subsession,)), [])
        self.assertEqual(
            store.query("SELECT prompt_id FROM turns WHERE session_id = ?", (subsession,)), [{"prompt_id": None}]
        )
        self.assertEqual(store.query("SELECT id FROM prompts WHERE session_id = ?", (sidekick,)), [{"id": sidekick_prompt}])

    def test_a_subsessions_own_subagents_become_grandchildren(self):
        store = self.store()
        sidekick, _, subsession, _ = self.sidekick_with_subsession(store)
        child = store.session("Child", parent=subsession, brokered=True)

        self.migrated()

        self.assertEqual(store.session_row(child)["parent_session_id"], subsession)
        self.assertEqual(store.session_row(subsession)["parent_session_id"], sidekick)

    def test_a_subsession_whose_row_was_never_written_gains_one_on_the_sidekicks_latest_turn(self):
        store = self.store()
        sidekick = store.session("Sidekick")
        first = store.turn(sidekick)
        store.message(sidekick, first, "Begin it")
        store.activity(sidekick, first, {"kind": "status", "text": "Thinking"})
        latest = store.turn(sidekick)
        store.message(sidekick, latest, "And another")
        store.activity(sidekick, latest, {"kind": "status", "text": "Still thinking"})
        store.message(sidekick, latest, "Done")
        subsession = store.session("Crash window", created_at=4_000, begun_by=sidekick_author(sidekick))
        store.turn(subsession, started_at=4_000, settled_at=4_100)

        self.migrated()

        rows = store.activities(sidekick)
        self.assertEqual(len(rows), 3)
        added = rows[-1]
        self.assertEqual(uuid.UUID(added["id"]).version, 4)
        self.assertEqual(added["turn_id"], latest)
        self.assertEqual(added["row_order"], 2)
        self.assertEqual(added["transcript_order"], 5)
        self.assertEqual(
            added["payload"],
            {
                "kind": "subagent",
                "status": "completed",
                "name": "Subagent",
                "description": "Crash window",
                "model": "sonnet",
                "session_id": subsession,
                "brokered": True,
                "duration_ms": 100,
                "delegated_at": 4_000,
            },
        )
        self.assertEqual(store.session_row(subsession)["parent_session_id"], sidekick)

    def test_a_subsession_of_a_sidekick_with_no_turns_stays_standalone(self):
        store = self.store()
        sidekick = store.session("Sidekick")
        subsession = store.session("Nowhere to stand", begun_by=sidekick_author(sidekick), settled_at=10)
        turn = store.turn(subsession)
        message = store.message(subsession, turn, "Go", author=sidekick_author(sidekick))
        before = store.message_payload(message)

        out = self.migrated()

        row = store.session_row(subsession)
        self.assertIsNone(row["parent_session_id"])
        self.assertIsNone(row["begun_by"])
        self.assertEqual(row["brokered"], 0)
        self.assertEqual(row["settled_at"], 10)
        self.assertEqual(store.message_payload(message), before)
        self.assertEqual(store.activities(sidekick), [])
        self.assertIn(subsession, out)

    def test_sidekick_acts_are_emptied(self):
        store = self.store()
        sidekick, _, subsession, _ = self.sidekick_with_subsession(store)
        store.sidekick_act(sidekick, subsession)
        store.sidekick_act(sidekick, new_id(), origin="studio")

        self.migrated()

        self.assertEqual(store.query("SELECT * FROM sidekick_acts"), [])

    def test_the_schema_and_its_migrations_are_left_as_they_are(self):
        store = self.store()
        self.sidekick_with_subsession(store)
        before = store.schema_and_migrations()

        self.migrated()

        self.assertEqual(store.schema_and_migrations(), before)


class StandaloneAndDanglingSubsessions(Workspace):
    def test_a_subsession_a_peers_sidekick_began_stays_a_standalone_session(self):
        store = self.store()
        subsession = store.session("From a peer", begun_by=peer_author(), settled_at=10)
        turn = store.turn(subsession)
        message = store.message(subsession, turn, "Hi", author=peer_author())
        prompt = store.prompt(subsession, author=peer_author())
        before = store.message_payload(message)

        self.migrated()

        row = store.session_row(subsession)
        self.assertIsNone(row["begun_by"])
        self.assertIsNone(row["parent_session_id"])
        self.assertEqual(row["brokered"], 0)
        self.assertEqual(row["settled_at"], 10)
        self.assertEqual(store.message_payload(message), before)
        self.assertEqual(store.query("SELECT id FROM prompts"), [{"id": prompt}])

    def test_an_orphaned_subsession_stays_a_standalone_session(self):
        store = self.store()
        parent = store.session("Parent")
        subagent_sidekick = store.session("Sidekick turned subagent", parent=parent, brokered=True)
        missing = store.session("Sidekick gone", begun_by=sidekick_author(new_id()))
        beneath_subagent = store.session("Sidekick a subagent", begun_by=sidekick_author(subagent_sidekick))
        itself = store.session("Began itself")
        store._execute("UPDATE sessions SET begun_by = ? WHERE id = ?", (compact(sidekick_author(itself)), itself))

        self.migrated()

        for session_id in (missing, beneath_subagent, itself):
            row = store.session_row(session_id)
            self.assertIsNone(row["begun_by"])
            self.assertIsNone(row["parent_session_id"])
            self.assertEqual(row["brokered"], 0)

    def test_two_subsessions_that_began_each_other_stay_standalone(self):
        store = self.store()
        first = store.session("First")
        second = store.session("Second", begun_by=sidekick_author(first))
        store._execute("UPDATE sessions SET begun_by = ? WHERE id = ?", (compact(sidekick_author(second)), first))
        store.turn(first)
        store.turn(second)

        self.migrated()

        for session_id in (first, second):
            self.assertIsNone(store.session_row(session_id)["parent_session_id"])

    def test_a_subsession_whose_sidekick_becomes_a_subagent_stays_standalone(self):
        store = self.store()
        root = store.session("Root sidekick")
        root_turn = store.turn(root)
        middle = store.session("Middle", begun_by=sidekick_author(root))
        middle_turn = store.turn(middle)
        leaf = store.session("Leaf", begun_by=sidekick_author(middle))
        leaf_turn = store.turn(leaf)
        below = store.session("Below", begun_by=sidekick_author(leaf))
        store.turn(below)
        store.subsession_row(root, root_turn, middle, title="Middle")
        leaf_row = store.subsession_row(middle, middle_turn, leaf, title="Leaf")
        below_row = store.subsession_row(leaf, leaf_turn, below, title="Below")

        out = self.migrated()

        self.assertEqual(store.session_row(middle)["parent_session_id"], root)
        leaf_after = store.session_row(leaf)
        self.assertIsNone(leaf_after["parent_session_id"])
        self.assertIsNone(leaf_after["begun_by"])
        self.assertEqual(leaf_after["brokered"], 0)
        self.assertEqual(store.activity_payload(leaf_row), {"kind": "status", "text": 'Started session "Leaf"'})
        self.assertIn(leaf, out)
        # Judged as the database will stand: the leaf stays top-level, so
        # what it began is a subagent of a top-level session after all.
        self.assertEqual(store.session_row(below)["parent_session_id"], leaf)
        self.assertEqual(store.activity_payload(below_row)["kind"], "subagent")

    def test_a_remote_subsession_row_becomes_a_status(self):
        store = self.store()
        sidekick = store.session("Sidekick")
        turn = store.turn(sidekick)
        row = store.subsession_row(sidekick, turn, new_id(), title="Deploy", origin="studio")

        self.migrated()

        self.assertEqual(
            store.activity_payload(row), {"kind": "status", "text": 'Started remote session "Deploy" on studio'}
        )

    def test_a_dangling_local_subsession_row_becomes_a_status(self):
        store = self.store()
        sidekick = store.session("Sidekick")
        turn = store.turn(sidekick)
        deleted = store.subsession_row(sidekick, turn, new_id(), title="Gone")
        peer_begun = store.session("Peer begun", begun_by=peer_author())
        standalone = store.subsession_row(sidekick, turn, peer_begun, title="Kept apart")
        nested = store.session("Nested", parent=store.session("Elsewhere"), brokered=True)
        beneath = store.subsession_row(sidekick, turn, nested, title="Beneath another")

        self.migrated()

        self.assertEqual(store.activity_payload(deleted), {"kind": "status", "text": 'Started session "Gone" (deleted)'})
        self.assertEqual(store.activity_payload(standalone), {"kind": "status", "text": 'Started session "Kept apart"'})
        self.assertEqual(store.activity_payload(beneath), {"kind": "status", "text": 'Started session "Beneath another"'})
        self.assertIsNone(store.session_row(nested)["begun_by"])

    def test_a_row_in_another_sessions_transcript_than_the_sidekick_that_began_it_becomes_a_status(self):
        store = self.store()
        sidekick = store.session("Sidekick")
        sidekick_turn = store.turn(sidekick)
        other = store.session("Other")
        other_turn = store.turn(other)
        subsession = store.session("Begun", begun_by=sidekick_author(sidekick))
        own = store.subsession_row(sidekick, sidekick_turn, subsession, title="Begun")
        stray = store.subsession_row(other, other_turn, subsession, title="Begun")

        self.migrated()

        self.assertEqual(store.activity_payload(own)["kind"], "subagent")
        self.assertEqual(store.activity_payload(stray), {"kind": "status", "text": 'Started session "Begun"'})


class PostUpgradeRecovery(Workspace):
    """A database the server that drops subsessions already migrated."""

    def test_each_schema_stands_on_its_side_of_the_migration_that_removes_subsessions(self):
        pre = self.store(channel="pre")
        post = self.store(channel="post", schema="post-upgrade")

        def shape(store: Store) -> tuple:
            versions = [row["version"] for row in store.query("SELECT version FROM __diesel_schema_migrations")]
            columns = [row["name"] for row in store.query("PRAGMA table_info(sessions)")]
            tables = {row["name"] for row in store.query("SELECT name FROM sqlite_master WHERE type = 'table'")}
            return versions, columns, tables

        pre_versions, pre_columns, pre_tables = shape(pre)
        post_versions, post_columns, post_tables = shape(post)
        self.assertNotIn(REMOVES_SUBSESSIONS, pre_versions)
        self.assertIn(REMOVES_SUBSESSIONS, post_versions, "the migration that removes subsessions is under migrations/")
        self.assertIn("begun_by", pre_columns)
        self.assertIn("sidekick_acts", pre_tables)
        self.assertNotIn("remote_parent", pre_columns)
        self.assertNotIn("begun_by", post_columns)
        self.assertNotIn("sidekick_acts", post_tables)
        self.assertIn("remote_parent", post_columns)
        self.assertIn("remote_subagents", post_tables)

    def test_an_intact_local_subsession_is_found_from_its_row_alone(self):
        store = self.store(schema="post-upgrade")
        sidekick = store.session("Sidekick")
        sidekick_turn = store.turn(sidekick)
        subsession = store.session("Recovered", created_at=1_200, settled_at=50, icon="wrench")
        turn = store.turn(subsession, started_at=2_000, settled_at=2_400, model="opus")
        delegated = store.message(subsession, turn, "Recover", author=sidekick_author(sidekick))
        store.prompt(subsession, author=sidekick_author(sidekick))
        row = store.subsession_row(sidekick, sidekick_turn, subsession, title="Recovered")
        remote = store.subsession_row(sidekick, sidekick_turn, new_id(), title="Far", origin="studio")
        deleted = store.subsession_row(sidekick, sidekick_turn, new_id(), title="Gone")
        before = store.schema_and_migrations()

        out = self.migrated()

        after = store.session_row(subsession)
        self.assertEqual(after["parent_session_id"], sidekick)
        self.assertEqual(after["brokered"], 1)
        self.assertIsNone(after["settled_at"])
        self.assertIsNone(after["icon"])
        self.assertEqual(
            store.activity_payload(row),
            {
                "kind": "subagent",
                "status": "completed",
                "name": "Subagent",
                "description": "Recovered",
                "model": "opus",
                "session_id": subsession,
                "brokered": True,
                "duration_ms": 400,
                "delegated_at": 1_200,
            },
        )
        self.assertEqual(store.message_payload(delegated)["role"], {"delegation": {"session_id": sidekick, "name": None}})
        self.assertEqual(store.query("SELECT id FROM prompts WHERE session_id = ?", (subsession,)), [])
        self.assertEqual(store.activity_payload(remote), {"kind": "status", "text": 'Started remote session "Far" on studio'})
        self.assertEqual(store.activity_payload(deleted), {"kind": "status", "text": 'Started session "Gone" (deleted)'})
        self.assertEqual(store.schema_and_migrations(), before)
        self.assertIn("recovery", out)

    def test_a_session_a_peer_owns_is_never_taken_for_a_subsession(self):
        store = self.store(schema="post-upgrade")
        sidekick = store.session("Sidekick")
        turn = store.turn(sidekick)
        owned = store.session(
            "Peer owned",
            remote_parent={
                "peer_fingerprint": "ab:cd",
                "peer_name": "studio",
                "parent_session_id": new_id(),
                "root_session_id": new_id(),
                "ancestor_depth": 0,
                "origin_max_depth": 4,
                "origin_max_concurrent": 10,
            },
        )
        row = store.subsession_row(sidekick, turn, owned, title="Peer owned")

        self.migrated()

        self.assertIsNone(store.session_row(owned)["parent_session_id"])
        self.assertEqual(store.activity_payload(row), {"kind": "status", "text": 'Started session "Peer owned"'})

    def test_a_second_run_finds_nothing_to_migrate(self):
        store = self.store(schema="post-upgrade")
        sidekick = store.session("Sidekick")
        turn = store.turn(sidekick)
        store.subsession_row(sidekick, turn, store.session("Recovered"))
        self.migrated()
        dumped = store.dump()
        backups = self.backups(self.data)

        out = self.migrated()

        self.assertEqual(store.dump(), dumped)
        self.assertEqual(len(backups), 1)
        self.assertEqual(self.backups(self.data), backups)
        self.assertIn("nothing to migrate", out)


class RunningTheScript(Workspace):
    def test_a_dry_run_reports_what_would_change_and_changes_nothing(self):
        store = self.pending_store()
        config = self.write_config(HIDING_CONFIG)
        dumped = store.dump()
        listing = self.listing(self.data, self.state, self.config)
        modified = store.path.stat().st_mtime_ns

        out = self.migrated("--dry-run")

        self.assertEqual(self.listing(self.data, self.state, self.config), listing)
        self.assertEqual(store.path.stat().st_mtime_ns, modified)
        self.assertEqual(store.dump(), dumped)
        self.assertEqual(config.read_bytes().decode("utf-8"), HIDING_CONFIG)
        self.assertIn("would change", out)
        self.assertIn("hideSubsessions", out)

    def test_a_dry_run_of_a_cleanly_closed_database_leaves_nothing_beside_it(self):
        store = self.pending_store()
        store.close_cleanly()
        listing = self.listing(self.data)
        modified = store.path.stat().st_mtime_ns

        out = self.migrated("--dry-run")

        self.assertIn("subsessions converted into brokered subagents: 1", out)
        self.assertEqual(self.listing(self.data), listing)
        self.assertEqual(store.path.stat().st_mtime_ns, modified)

    def test_a_dry_run_is_not_stopped_by_a_running_server(self):
        self.pending_store()
        self.hold_lock()
        self.write_runtime(os.getpid())

        self.migrated("--dry-run")

    def test_a_run_backs_up_what_it_changes_and_a_second_run_changes_nothing(self):
        store = self.pending_store()
        dumped = store.dump()
        config = self.write_config(HIDING_CONFIG)

        self.migrated()

        (database_backup,) = self.backups(self.data)
        (config_backup,) = self.backups(self.config)
        stamp = r"\.bak-\d{8}T\d{6}$"
        self.assertRegex(database_backup, r"^shaman\.db" + stamp)
        self.assertRegex(config_backup, r"^shaman\.jsonc" + stamp)
        self.assertEqual(dump(self.data / database_backup), dumped)
        self.assertEqual((self.config / config_backup).read_bytes().decode("utf-8"), HIDING_CONFIG)
        self.assertEqual(config.read_bytes().decode("utf-8"), CLEANED_CONFIG)
        migrated = store.dump()

        out = self.migrated()

        self.assertEqual(store.dump(), migrated)
        self.assertEqual(self.backups(self.data), [database_backup])
        self.assertEqual(self.backups(self.config), [config_backup])
        self.assertIn("nothing to migrate", out)

    def test_a_database_with_nothing_to_migrate_is_never_backed_up(self):
        store = self.store()
        store.session("Plain")

        self.migrated()

        self.assertEqual(self.backups(self.data), [])

    def test_the_channel_comes_from_the_environment_else_release(self):
        named = self.pending_store("dev")
        release = self.pending_store()

        self.migrated(environ={"SHAMAN_CHANNEL": "dev"})

        self.assertEqual(len(self.backups(self.data / "dev")), 1)
        self.assertEqual(self.backups(self.data), [])
        self.assertTrue(any(row["parent_session_id"] for row in named.query("SELECT * FROM sessions")))
        self.assertFalse(any(row["parent_session_id"] for row in release.query("SELECT * FROM sessions")))

        self.migrated("--channel", "release", environ={"SHAMAN_CHANNEL": "dev"})

        self.assertEqual(len(self.backups(self.data)), 1)

    def test_a_channel_outside_the_alphabet_is_refused(self):
        code, _, err = self.run_script("--channel", "../elsewhere")

        self.assertEqual(code, 2)
        self.assertIn("channel", err)

    def test_all_channels_migrates_every_channel_and_cleans_the_config_once(self):
        stores = [self.pending_store(name) for name in ("release", "dev", "my.branch_1")]
        stray = self.data / "not a channel"
        stray.mkdir()
        Store(stray / "shaman.db")
        (self.data / "empty").mkdir()
        self.write_config(HIDING_CONFIG)

        self.migrated("--all-channels")

        for store in stores:
            self.assertEqual(len(self.backups(store.path.parent)), 1, store.path)
        self.assertEqual(self.backups(stray), [])
        self.assertEqual(len(self.backups(self.config)), 1)
        self.assertEqual((self.config / "shaman.jsonc").read_bytes().decode("utf-8"), CLEANED_CONFIG)

    def test_db_names_a_database_and_cleans_a_config_only_when_named_too(self):
        store = Store(self.root / "elsewhere.db")
        sidekick = store.session("Sidekick")
        store.subsession_row(sidekick, store.turn(sidekick), store.session("Sub", begun_by=sidekick_author(sidekick)))
        self.write_config(HIDING_CONFIG)

        self.migrated("--db", str(store.path))

        self.assertEqual((self.config / "shaman.jsonc").read_bytes().decode("utf-8"), HIDING_CONFIG)
        named = self.root / "named.jsonc"
        named.write_bytes(HIDING_CONFIG.encode("utf-8"))

        self.migrated("--db", str(store.path), "--config", str(named))

        self.assertEqual(named.read_bytes().decode("utf-8"), CLEANED_CONFIG)
        self.assertEqual((self.config / "shaman.jsonc").read_bytes().decode("utf-8"), HIDING_CONFIG)

    def test_a_named_config_that_is_missing_stops_the_run_before_anything_changes(self):
        store = self.pending_store()
        dumped = store.dump()

        code, _, err = self.run_script("--config", str(self.root / "missing.jsonc"))

        self.assertEqual(code, 2)
        self.assertIn("missing.jsonc", err)
        self.assertEqual(store.dump(), dumped)

    def test_the_script_runs_as_a_program(self):
        store = self.pending_store()
        dumped = store.dump()

        finished = subprocess.run(
            [sys.executable, str(SCRIPT), "--dry-run"],
            capture_output=True,
            text=True,
            env=dict(
                {name: value for name, value in os.environ.items() if not name.startswith(("SHAMAN_", "XDG_"))},
                **self.environ,
            ),
        )

        self.assertEqual(finished.returncode, 0, finished.stderr)
        self.assertIn("subsessions converted into brokered subagents: 1", finished.stdout)
        self.assertEqual(store.dump(), dumped)

    def test_no_config_leaves_the_config_alone(self):
        self.pending_store()
        self.write_config(HIDING_CONFIG)

        self.migrated("--no-config")

        self.assertEqual((self.config / "shaman.jsonc").read_bytes().decode("utf-8"), HIDING_CONFIG)

    def test_db_and_channel_flags_cannot_be_combined(self):
        for flags in (["--db", "x.db", "--channel", "dev"], ["--db", "x.db", "--all-channels"], ["--config", "c", "--no-config"]):
            with self.subTest(flags=flags):
                code, _, _ = self.run_script(*flags)
                self.assertEqual(code, 2)

    def test_the_primary_config_document_wins(self):
        self.pending_store()
        primary = self.write_config(HIDING_CONFIG, "shaman.jsonc")
        fallback = self.write_config(HIDING_CONFIG, "shaman.json")

        self.migrated()

        self.assertEqual(primary.read_bytes().decode("utf-8"), CLEANED_CONFIG)
        self.assertEqual(fallback.read_bytes().decode("utf-8"), HIDING_CONFIG)

    def test_the_fallback_config_document_is_cleaned_when_alone(self):
        self.pending_store()
        fallback = self.write_config(HIDING_CONFIG, "shaman.json")

        self.migrated()

        self.assertEqual(fallback.read_bytes().decode("utf-8"), CLEANED_CONFIG)

    @unittest.skipIf(IS_WINDOWS, "Windows keeps no POSIX mode bits")
    def test_the_config_document_keeps_its_permissions(self):
        self.pending_store()
        config = self.write_config(HIDING_CONFIG)
        os.chmod(config, 0o600)

        self.migrated()

        self.assertEqual(stat.S_IMODE(os.stat(config).st_mode), 0o600)

    def test_an_unusual_config_is_left_alone_with_a_warning(self):
        self.pending_store()
        text = '{\n  "sidekick": {\n    "hideSubsessions": /* why */ true\n  }\n}\n'
        config = self.write_config(text)

        code, out, err = self.run_script()

        self.assertEqual(code, 0)
        self.assertEqual(config.read_bytes().decode("utf-8"), text)
        self.assertIn(str(config), err)
        self.assertIn("sidekick.hideSubsessions", err)
        self.assertEqual(self.backups(self.config), [])

    def test_a_file_that_is_no_shaman_database_fails(self):
        path = self.root / "other.db"
        connection = sqlite3.connect(str(path))
        connection.execute("CREATE TABLE things (id INTEGER)")
        connection.commit()
        connection.close()

        code, _, err = self.run_script("--db", str(path))

        self.assertEqual(code, 1)
        self.assertIn("sessions", err)

    def test_a_channel_with_no_database_has_nothing_to_migrate(self):
        out = self.migrated("--channel", "fresh")

        self.assertIn("no database", out.lower())


class RunningServerPreflight(Workspace):
    def assert_refused(self, *argv: str) -> str:
        code, _, err = self.run_script(*argv)
        self.assertEqual(code, 1, err)
        return err

    def test_a_held_election_lock_refuses_the_run(self):
        store = self.pending_store()
        config = self.write_config(HIDING_CONFIG)
        dumped = store.dump()
        self.hold_lock()

        err = self.assert_refused()

        self.assertIn("server.lock", err)
        self.assertEqual(store.dump(), dumped)
        self.assertEqual(config.read_bytes().decode("utf-8"), HIDING_CONFIG)
        self.assertEqual(self.backups(self.data), [])

    def test_a_live_process_in_the_runtime_descriptor_refuses_the_run(self):
        store = self.pending_store()
        dumped = store.dump()
        self.write_runtime(os.getpid())

        err = self.assert_refused()

        self.assertIn(str(os.getpid()), err)
        self.assertEqual(store.dump(), dumped)

    def test_a_runtime_descriptor_a_crash_left_does_not_refuse_the_run(self):
        store = self.pending_store()
        finished = subprocess.run([sys.executable, "-c", "import os; print(os.getpid())"], capture_output=True, text=True)
        self.write_runtime(int(finished.stdout.strip()))

        self.migrated()

        self.assertEqual(len(self.backups(self.data)), 1)
        self.assertNotEqual(store.dump(), [])

    def test_all_channels_refuses_every_channel_when_any_is_running(self):
        stores = [self.pending_store(name) for name in ("release", "dev", "zeta")]
        dumps = [store.dump() for store in stores]
        config = self.write_config(HIDING_CONFIG)
        self.hold_lock("zeta")

        err = self.assert_refused("--all-channels")

        self.assertIn("zeta", err)
        self.assertEqual([store.dump() for store in stores], dumps)
        self.assertEqual(config.read_bytes().decode("utf-8"), HIDING_CONFIG)
        for store in stores:
            self.assertEqual(self.backups(store.path.parent), [])

    def test_all_channels_refuses_every_channel_when_a_live_process_runs_any(self):
        stores = [self.pending_store(name) for name in ("release", "dev", "zeta")]
        dumps = [store.dump() for store in stores]
        config = self.write_config(HIDING_CONFIG)
        self.write_runtime(os.getpid(), "dev")

        err = self.assert_refused("--all-channels")

        self.assertIn(str(os.getpid()), err)
        self.assertEqual([store.dump() for store in stores], dumps)
        self.assertEqual(config.read_bytes().decode("utf-8"), HIDING_CONFIG)
        for store in stores:
            self.assertEqual(self.backups(store.path.parent), [])

    def test_a_database_in_a_channels_data_directory_is_guarded_by_that_channel(self):
        store = self.pending_store("dev")
        self.hold_lock("dev")

        self.assert_refused("--db", str(store.path))

    def test_a_server_letting_its_lock_go_while_the_script_waits_does_not_refuse_the_run(self):
        self.pending_store()
        held = self.hold_lock()
        stopping = threading.Timer(0.1, self.let_go, (held,))
        stopping.start()
        try:
            self.migrated(server_wait=10)
        finally:
            stopping.join()

        self.assertEqual(len(self.backups(self.data)), 1)

    def test_the_lock_is_let_go_after_the_run(self):
        self.pending_store()

        self.migrated()

        self.hold_lock()


class ConfigDocumentEditing(unittest.TestCase):
    """`strip_hide_subsessions` answers the edited text, or None where nothing
    changes, and a warning where the document is left as it is."""

    def edited(self, text: str) -> str:
        result, warning = migrate.strip_hide_subsessions(text)
        self.assertIsNone(warning)
        self.assertIsNotNone(result)
        return result

    def unchanged(self, text: str):
        result, warning = migrate.strip_hide_subsessions(text)
        self.assertIsNone(result)
        return warning

    def test_an_emptied_sidekick_group_goes_with_the_setting(self):
        self.assertEqual(self.edited(HIDING_CONFIG), CLEANED_CONFIG)

    def test_the_sidekick_group_stays_while_it_holds_anything_else(self):
        text = '{\n  "sidekick": {\n    "hideSubsessions": true,\n    "future": 1, // kept\n  },\n}\n'
        self.assertEqual(self.edited(text), '{\n  "sidekick": {\n    "future": 1, // kept\n  },\n}\n')

    def test_the_last_member_takes_the_comma_before_it(self):
        text = '{\n\t"sidekick": {\n\t\t"future": 1,\n\t\t"hideSubsessions": false\n\t}\n}'
        self.assertEqual(self.edited(text), '{\n\t"sidekick": {\n\t\t"future": 1\n\t}\n}')

    def test_a_trailing_comma_is_kept_where_the_author_wrote_one(self):
        text = '{\n  "a": 1,\n  "sidekick": {\n    "hideSubsessions": true,\n  },\n}\n'
        self.assertEqual(self.edited(text), '{\n  "a": 1,\n}\n')

    def test_a_group_left_holding_only_comments_goes_with_them(self):
        text = '{\n  "a": 1,\n  "sidekick": { // hide the clutter\n    "hideSubsessions": true\n  }\n}\n'
        self.assertEqual(self.edited(text), '{\n  "a": 1\n}\n')
        text = '{\n  // Mine.\n  "sidekick": {\n    /* Why. */\n    "hideSubsessions": true,\n  },\n}\n'
        self.assertEqual(self.edited(text), '{\n  // Mine.\n}\n')

    def test_a_trailing_line_comment_goes_with_its_line(self):
        text = '{\n  "sidekick": {\n    "x": 2,\n    "hideSubsessions": true // tidy\n  }\n}\n'
        self.assertEqual(self.edited(text), '{\n  "sidekick": {\n    "x": 2\n  }\n}\n')

    def test_a_group_emptied_of_its_only_line_goes_with_it(self):
        text = '{\n  "theme": "dark",\n  "sidekick": {\n    "hideSubsessions": true // tidy\n  }\n}\n'
        self.assertEqual(self.edited(text), '{\n  "theme": "dark"\n}\n')

    def test_inline_objects_are_edited_inline(self):
        self.assertEqual(self.edited('{"a": 1, "sidekick": {"hideSubsessions": true}}'), '{"a": 1}')
        self.assertEqual(self.edited('{"sidekick": {"hideSubsessions": true}, "a": 1}'), '{"a": 1}')
        self.assertEqual(
            self.edited('{"sidekick": {"hideSubsessions": true, "b": 2}}'), '{"sidekick": {"b": 2}}'
        )

    def test_a_byte_order_mark_is_kept(self):
        self.assertEqual(self.edited("\ufeff" + HIDING_CONFIG), "\ufeff" + CLEANED_CONFIG)

    def test_crlf_line_endings_are_kept(self):
        text = HIDING_CONFIG.replace("\n", "\r\n")
        self.assertEqual(self.edited(text), CLEANED_CONFIG.replace("\n", "\r\n"))

    def test_a_document_without_the_setting_is_unchanged(self):
        for text in ("", "// nothing\n", '{"theme": "dark"}', '{"sidekick": {}}', '{"other": {"hideSubsessions": 1}}'):
            with self.subTest(text=text):
                self.assertIsNone(self.unchanged(text))

    def test_unusual_documents_are_left_alone_with_a_warning(self):
        cases = [
            '{"sidekick": true, "hideSubsessions": 1}',
            '{"sidekick": {"hideSubsessions": /* c */ true}}',
            '{"sidekick": {"hideSubsessions" // c\n : true}}',
            '{"sidekick": {"hideSubsessions": true,}',
            '{"sidekick": {"hideSubsessions": true, "hideSubsessions": false}}',
            '{"sidekick": {"hideSubsessions": true}, "sidekick": {}}',
            "['hideSubsessions']",
            "{'sidekick': {'hideSubsessions': true}}",
        ]
        for text in cases:
            with self.subTest(text=text):
                warning = self.unchanged(text)
                self.assertIsNotNone(warning)
                self.assertIn("sidekick.hideSubsessions", warning)


class PlatformRoots(unittest.TestCase):
    """`resolve_roots` mirrors where Shaman keeps its data, state and config
    roots on each platform, however the platform running the tests spells
    paths."""

    def roots(self, platform: str, home: str, **environ: str):
        return migrate.resolve_roots(environ, platform, home)

    def test_macos_keeps_state_beside_data(self):
        roots = self.roots("darwin", "/Users/ada")
        self.assertEqual(roots.data_base, PurePosixPath("/Users/ada/Library/Application Support/shaman"))
        self.assertEqual(roots.state_base, roots.data_base)
        self.assertEqual(roots.config_root, PurePosixPath("/Users/ada/.config/shaman"))

    def test_linux_follows_xdg_where_it_is_absolute(self):
        roots = self.roots(
            "linux", "/home/ada", XDG_DATA_HOME="/xdg/data", XDG_STATE_HOME="relative", XDG_CONFIG_HOME="/xdg/config"
        )
        self.assertEqual(roots.data_base, PurePosixPath("/xdg/data/shaman"))
        self.assertEqual(roots.state_base, PurePosixPath("/home/ada/.local/state/shaman"))
        self.assertEqual(roots.config_root, PurePosixPath("/xdg/config/shaman"))
        bare = self.roots("linux", "/home/ada")
        self.assertEqual(bare.data_base, PurePosixPath("/home/ada/.local/share/shaman"))

    def test_windows_prefers_the_known_folder_to_the_environment(self):
        roots = migrate.resolve_roots(
            {"LOCALAPPDATA": r"C:\Stale"}, "win32", r"C:\Users\ada", local_app_data=r"D:\Local"
        )
        self.assertEqual(roots.data_base, PureWindowsPath(r"D:\Local\shaman"))

    def test_windows_keeps_both_in_local_app_data(self):
        roots = self.roots("win32", r"C:\Users\ada", LOCALAPPDATA=r"C:\Users\ada\AppData\Local", XDG_CONFIG_HOME="/x")
        self.assertEqual(roots.data_base, PureWindowsPath(r"C:\Users\ada\AppData\Local\shaman"))
        self.assertEqual(roots.state_base, roots.data_base)
        self.assertEqual(roots.config_root, PureWindowsPath(r"C:\Users\ada\.config\shaman"))

    @unittest.skipUnless(IS_WINDOWS, "known folders are Windows' own")
    def test_windows_reads_its_known_folders(self):
        local = migrate.known_folder(migrate.LOCAL_APP_DATA_FOLDER)
        profile = migrate.known_folder(migrate.PROFILE_FOLDER)
        self.assertEqual(os.path.normcase(local), os.path.normcase(os.environ["LOCALAPPDATA"]))
        self.assertEqual(os.path.normcase(profile), os.path.normcase(os.environ["USERPROFILE"]))
        roots = migrate.this_users_roots({})
        self.assertEqual(str(roots.data_base).lower(), os.path.join(local, "shaman").lower())

    def test_shamans_own_variables_win(self):
        roots = self.roots(
            "linux",
            "/home/ada",
            SHAMAN_DATA_DIR="/d",
            SHAMAN_STATE_DIR="/s",
            SHAMAN_CONFIG_DIR="/c",
            XDG_CONFIG_HOME="/xdg",
        )
        self.assertEqual(
            (roots.data_base, roots.state_base, roots.config_root),
            (PurePosixPath("/d"), PurePosixPath("/s"), PurePosixPath("/c")),
        )


class Portability(unittest.TestCase):
    def test_the_script_parses_as_python_3_8(self):
        source = SCRIPT.read_text(encoding="utf-8")
        ast.parse(source, filename=str(SCRIPT), feature_version=(3, 8))

    def test_the_script_imports_nothing_beyond_the_standard_library(self):
        tree = ast.parse(SCRIPT.read_text(encoding="utf-8"))
        imported = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                imported.update(alias.name.split(".")[0] for alias in node.names)
            elif isinstance(node, ast.ImportFrom) and node.module:
                imported.add(node.module.split(".")[0])
        standard = {
            "__future__", "argparse", "ctypes", "datetime", "errno", "fcntl", "json", "msvcrt", "os", "re",
            "shutil", "sqlite3", "stat", "sys", "tempfile", "time", "typing", "uuid", "pathlib",
        }
        self.assertLessEqual(imported, standard)


if __name__ == "__main__":
    unittest.main()
