#!/usr/bin/env python3
"""Migrates a Shaman database's subsessions onto brokered subagents (ADR-0094).

Shaman no longer has subsessions: a session a sidekick began is a brokered
subagent beneath that sidekick, like any other. This one-off script converts
what an older Shaman stored, and strips the retired `sidekick.hideSubsessions`
setting from the active config document:

  * An intact local subsession becomes a brokered subagent of the sidekick that
    began it. The sidekick's row for it becomes a subagent row, gaining one if
    it never got one; the sidekick's messages in it become delegations; and its
    prompts are let go.
  * A subsession a paired peer's sidekick began, or one whose sidekick is gone
    or is itself a subagent, stays a standalone session.
  * A row for a subsession on a remote, or for one that is gone or stays
    standalone, becomes a status row naming it.
  * What a sidekick acted on (`sidekick_acts`) is emptied.

Run it before upgrading. Run after upgrading, it finds the subsessions the
upgrade left behind from the sidekicks' rows alone (recovery mode). It changes
rows only, never the schema, all of one database in a single transaction, and
says what it changed. Where anything would change, it first backs the database
up to `<db>.bak-<YYYYMMDDTHHMMSS>` and the config document to
`<config>.bak-<YYYYMMDDTHHMMSS>` (UTC); a second run changes nothing and backs
nothing up.

Stop Shaman first: the script refuses to run while a Server holds a targeted
channel. To roll back, stop Shaman, put the backups back in place of
`shaman.db` (deleting any `shaman.db-wal` and `shaman.db-shm` beside it) and the
config document, and reinstall the older Shaman.

Needs Python 3.8 or later and nothing beyond its standard library.
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import re
import shutil
import sqlite3
import stat
import sys
import tempfile
import uuid
from pathlib import Path, PurePath, PurePosixPath, PureWindowsPath
from typing import Dict, List, Mapping, NamedTuple, Optional, Sequence, Tuple

RELEASE = "release"
CHANNEL_ALPHABET = re.compile(r"[A-Za-z0-9._-]+\Z")
DATABASE_FILE = "shaman.db"
PRIMARY_CONFIG_FILE = "shaman.jsonc"
FALLBACK_CONFIG_FILE = "shaman.json"
LOCK_FILE = "server.lock"
RUNTIME_FILE = "runtime.json"
SETTING = "sidekick.hideSubsessions"

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_USAGE = 2


class MigrationError(Exception):
    """Something that stops the migration, said in words for its user."""


# --------------------------------------------------------------------------
# Where Shaman keeps its files
# --------------------------------------------------------------------------


class Roots(NamedTuple):
    """The bases a channel's data and state directories are found beneath,
    and the config root every channel shares."""

    data_base: PurePath
    state_base: PurePath
    config_root: PurePath


def resolve_roots(environ: Mapping[str, str], platform: str, home: str) -> Roots:
    """The roots Shaman resolves on `platform` (a `sys.platform` value) for a
    user whose home is `home`: the `dirs` crate's data and state directories,
    each overridden by `SHAMAN_DATA_DIR` and `SHAMAN_STATE_DIR`, and the config
    root `crates/shaman-managed-client/src/channel.rs` resolves."""
    flavour = PureWindowsPath if platform == "win32" else PurePosixPath
    home_path = flavour(home)

    def named(variable: str) -> Optional[PurePath]:
        value = environ.get(variable)
        return flavour(value) if value else None

    def absolute(variable: str) -> Optional[PurePath]:
        path = named(variable)
        return path if path is not None and path.is_absolute() else None

    if platform == "darwin":
        data_base = home_path / "Library" / "Application Support" / "shaman"
        state_base = data_base
    elif platform == "win32":
        local = absolute("LOCALAPPDATA") or home_path / "AppData" / "Local"
        data_base = local / "shaman"
        state_base = data_base
    else:
        data_base = (absolute("XDG_DATA_HOME") or home_path / ".local" / "share") / "shaman"
        state_base = (absolute("XDG_STATE_HOME") or home_path / ".local" / "state") / "shaman"
    config_root = named("SHAMAN_CONFIG_DIR")
    if config_root is None:
        xdg_config = absolute("XDG_CONFIG_HOME")
        config_root = xdg_config / "shaman" if xdg_config is not None else home_path / ".config" / "shaman"
    return Roots(
        data_base=named("SHAMAN_DATA_DIR") or data_base,
        state_base=named("SHAMAN_STATE_DIR") or state_base,
        config_root=config_root,
    )


def home_of(environ: Mapping[str, str]) -> str:
    variable = "USERPROFILE" if sys.platform == "win32" else "HOME"
    return environ.get(variable) or str(Path.home())


class Target(NamedTuple):
    """One database to migrate, and the state directory of the channel whose
    Server would hold it, where one is known."""

    label: str
    database: Path
    state_dir: Optional[Path]


def channel_root(base: Path, channel: str) -> Path:
    return base if channel == RELEASE else base / channel


def is_channel(name: str) -> bool:
    return bool(CHANNEL_ALPHABET.match(name)) and name not in (".", "..")


def channel_target(roots: Roots, channel: str) -> Target:
    return Target(
        label=f"channel {channel}",
        database=channel_root(Path(roots.data_base), channel) / DATABASE_FILE,
        state_dir=channel_root(Path(roots.state_base), channel),
    )


def every_channel(roots: Roots) -> List[Target]:
    """`release` and every channel beneath the data base holding a database."""
    targets = [channel_target(roots, RELEASE)]
    data_base = Path(roots.data_base)
    if data_base.is_dir():
        for entry in sorted(data_base.iterdir(), key=lambda path: path.name):
            if entry.name != RELEASE and is_channel(entry.name) and (entry / DATABASE_FILE).is_file():
                targets.append(channel_target(roots, entry.name))
    return [target for target in targets if target.database.is_file()]


def database_target(roots: Roots, database: Path) -> Target:
    """A database named outright, guarded by the channel whose data directory
    holds it, where one does."""
    resolved = database.resolve()
    data_base = Path(roots.data_base).resolve()
    directory = resolved.parent
    state_dir = None
    if directory == data_base:
        state_dir = Path(roots.state_base)
    elif directory.parent == data_base and is_channel(directory.name) and directory.name != RELEASE:
        state_dir = Path(roots.state_base) / directory.name
    return Target(label=str(database), database=database, state_dir=state_dir)


def active_config_document(config_root: Path) -> Optional[Path]:
    for name in (PRIMARY_CONFIG_FILE, FALLBACK_CONFIG_FILE):
        if (config_root / name).is_file():
            return config_root / name
    return None


# --------------------------------------------------------------------------
# Refusing to run beside a Server
# --------------------------------------------------------------------------


class ChannelGuard:
    """A channel's election lock, held while this migrates it, so no Server
    starts on it meanwhile; taking it fails while a Server runs."""

    def __init__(self, state_dir: Path):
        self.state_dir = state_dir
        self._descriptor: Optional[int] = None

    def take(self) -> Optional[str]:
        """Takes the lock, or says why the channel's Server is running."""
        lock = self.state_dir / LOCK_FILE
        self._descriptor = os.open(str(lock), os.O_RDWR | os.O_CREAT, 0o600)
        if not _try_lock(self._descriptor):
            self.release()
            return f"a Shaman server holds {lock}"
        pid = _recorded_pid(self.state_dir / RUNTIME_FILE)
        if pid is not None and _is_running(pid):
            return f"the process {pid} named in {self.state_dir / RUNTIME_FILE} is running"
        return None

    def release(self) -> None:
        if self._descriptor is not None:
            _unlock(self._descriptor)
            os.close(self._descriptor)
            self._descriptor = None


def _recorded_pid(descriptor: Path) -> Optional[int]:
    try:
        recorded = json.loads(descriptor.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    pid = recorded.get("pid") if isinstance(recorded, dict) else None
    return pid if isinstance(pid, int) and not isinstance(pid, bool) and pid > 0 else None


if sys.platform == "win32":
    import ctypes
    import msvcrt
    from ctypes import wintypes

    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

    class _Overlapped(ctypes.Structure):
        _fields_ = [
            ("Internal", ctypes.c_void_p),
            ("InternalHigh", ctypes.c_void_p),
            ("Offset", wintypes.DWORD),
            ("OffsetHigh", wintypes.DWORD),
            ("hEvent", wintypes.HANDLE),
        ]

    _kernel32.LockFileEx.argtypes = [
        wintypes.HANDLE,
        wintypes.DWORD,
        wintypes.DWORD,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.POINTER(_Overlapped),
    ]
    _kernel32.LockFileEx.restype = wintypes.BOOL
    _kernel32.UnlockFileEx.argtypes = [
        wintypes.HANDLE,
        wintypes.DWORD,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.POINTER(_Overlapped),
    ]
    _kernel32.UnlockFileEx.restype = wintypes.BOOL
    _kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    _kernel32.OpenProcess.restype = wintypes.HANDLE
    _kernel32.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
    _kernel32.GetExitCodeProcess.restype = wintypes.BOOL
    _kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    _kernel32.CloseHandle.restype = wintypes.BOOL

    _LOCKFILE_FAIL_IMMEDIATELY = 0x1
    _LOCKFILE_EXCLUSIVE_LOCK = 0x2
    _ERROR_LOCK_VIOLATION = 33
    _ERROR_ACCESS_DENIED = 5
    _PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
    _STILL_ACTIVE = 259
    _WHOLE = 0xFFFFFFFF

    def _try_lock(descriptor: int) -> bool:
        # The whole file, as fs2 locks it for the Server.
        handle = msvcrt.get_osfhandle(descriptor)
        flags = _LOCKFILE_EXCLUSIVE_LOCK | _LOCKFILE_FAIL_IMMEDIATELY
        if _kernel32.LockFileEx(handle, flags, 0, _WHOLE, _WHOLE, ctypes.byref(_Overlapped())):
            return True
        error = ctypes.get_last_error()
        if error == _ERROR_LOCK_VIOLATION:
            return False
        raise ctypes.WinError(error)

    def _unlock(descriptor: int) -> None:
        handle = msvcrt.get_osfhandle(descriptor)
        _kernel32.UnlockFileEx(handle, 0, _WHOLE, _WHOLE, ctypes.byref(_Overlapped()))

    def _is_running(pid: int) -> bool:
        process = _kernel32.OpenProcess(_PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not process:
            # A process this user may not query is still a process.
            return ctypes.get_last_error() == _ERROR_ACCESS_DENIED
        try:
            code = wintypes.DWORD()
            if not _kernel32.GetExitCodeProcess(process, ctypes.byref(code)):
                return True
            return code.value == _STILL_ACTIVE
        finally:
            _kernel32.CloseHandle(process)

else:
    import errno
    import fcntl

    def _try_lock(descriptor: int) -> bool:
        # flock, as fs2 locks it for the Server.
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as error:
            if error.errno in (errno.EWOULDBLOCK, errno.EAGAIN, errno.EACCES):
                return False
            raise
        return True

    def _unlock(descriptor: int) -> None:
        fcntl.flock(descriptor, fcntl.LOCK_UN)

    def _is_running(pid: int) -> bool:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return False
        except PermissionError:
            return True
        return True


# --------------------------------------------------------------------------
# The database
# --------------------------------------------------------------------------


def compact(value) -> str:
    """JSON as serde_json writes it."""
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False)


def decoded(text: Optional[str]):
    if text is None:
        return None
    try:
        return json.loads(text)
    except ValueError:
        return None


class StoredSession(NamedTuple):
    id: str
    title: str
    created_at: int
    parent: Optional[str]
    peer_owned: bool
    begun_by: Optional[dict]
    model: Optional[str]


class SubsessionRow(NamedTuple):
    """A sidekick's row for a session it began: the Activity::Subsession."""

    id: str
    sidekick: str
    target: str
    origin: Optional[str]
    title: str
    prompt: str


class Plan:
    """Everything a database holds still to migrate, as the writes that
    migrate it, with what each category amounts to for the report."""

    def __init__(self, mode: str):
        self.mode = mode
        self.conversions: List[Tuple[str, str]] = []
        self.standalone: List[Tuple[str, str]] = []
        self.activity_rewrites: List[Tuple[str, str]] = []
        self.activity_inserts: List[Tuple[str, str, str, int, int, str]] = []
        self.message_rewrites: List[Tuple[str, str]] = []
        self.prompts: int = 0
        self.unlinked_turns: int = 0
        self.begun_by: int = 0
        self.sidekick_acts: int = 0
        self.counts: Dict[str, int] = {}

    def count(self, category: str) -> None:
        self.counts[category] = self.counts.get(category, 0) + 1

    def is_empty(self) -> bool:
        return not (
            self.conversions
            or self.activity_rewrites
            or self.activity_inserts
            or self.message_rewrites
            or self.prompts
            or self.unlinked_turns
            or self.begun_by
            or self.sidekick_acts
        )

    def report(self) -> List[str]:
        """A line for each category of change, and one for each session
        left where it stands and why."""
        lines = []

        def say(amount: int, what: str) -> None:
            if amount:
                lines.append(f"  {what}: {amount}")

        say(len(self.conversions), "subsessions converted into brokered subagents")
        say(self.counts.get("subagent", 0), "subsession rows rewritten as subagent rows")
        say(len(self.activity_inserts), "subagent rows added where the sidekick never got one")
        say(len(self.message_rewrites), "sidekick messages turned into delegations")
        say(self.prompts, "prompts of converted subsessions removed")
        say(self.unlinked_turns, "turns of converted subsessions unlinked from their prompts")
        say(self.counts.get("remote", 0), "rows for remote subsessions rewritten as status rows")
        say(self.counts.get("deleted", 0), "rows for deleted subsessions rewritten as status rows")
        say(self.counts.get("standalone", 0), "rows for standalone sessions rewritten as status rows")
        say(self.begun_by, "sessions whose begun_by is cleared")
        say(self.sidekick_acts, "sidekick_acts rows deleted")
        for session_id, reason in self.standalone:
            lines.append(f"  session {session_id} stays where it is: {reason}")
        return lines


def columns_of(connection: sqlite3.Connection, table: str) -> List[str]:
    return [row[1] for row in connection.execute(f"PRAGMA table_info({table})")]


def has_table(connection: sqlite3.Connection, table: str) -> bool:
    found = connection.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", (table,))
    return found.fetchone() is not None


def turn_payloads(connection: sqlite3.Connection, session_id: str) -> List[dict]:
    rows = connection.execute("SELECT payload FROM turns WHERE session_id = ? ORDER BY row_order", (session_id,))
    return [payload if isinstance(payload, dict) else {} for payload in (decoded(row[0]) for row in rows)]


def first_line(text: str) -> Optional[str]:
    for line in text.splitlines():
        if line.strip():
            return line.strip()
    return None


def subagent_payload(
    connection: sqlite3.Connection, subsession: StoredSession, row: Optional[SubsessionRow]
) -> dict:
    """The subagent row the sidekick keeps for `subsession`, derived from what
    the subsession's own turns say and from `row`, the subsession row it
    replaces, where there is one."""
    turns = turn_payloads(connection, subsession.id)
    latest = turns[-1] if turns else None
    status = "completed"
    if latest is not None:
        status = {"completed": "completed", "failed": "failed", "interrupted": "interrupted"}.get(
            latest.get("status"), "failed"
        )
    description = (
        (row.title if row is not None and row.title else None)
        or subsession.title
        or (first_line(row.prompt) if row is not None else None)
        or "Subagent"
    )
    model = None
    if latest is not None:
        agent = latest.get("agent")
        if isinstance(agent, dict) and isinstance(agent.get("selection"), dict):
            model = agent["selection"].get("model")
    model = model or subsession.model
    durations = [
        turn["settled_at"] - turn["started_at"]
        for turn in turns
        if isinstance(turn.get("started_at"), int)
        and isinstance(turn.get("settled_at"), int)
        and turn["settled_at"] >= turn["started_at"]
    ]
    return {
        "kind": "subagent",
        "status": status,
        "name": "Subagent",
        "description": description,
        "model": model,
        "session_id": subsession.id,
        "brokered": True,
        "duration_ms": sum(durations) if durations else None,
        "delegated_at": subsession.created_at,
    }


def plan_database(connection: sqlite3.Connection) -> Plan:
    """What `connection`'s database holds still to migrate, read without
    writing anything."""
    session_columns = columns_of(connection, "sessions")
    if not session_columns:
        raise MigrationError("it holds no sessions table, so it is not a Shaman database")
    has_begun_by = "begun_by" in session_columns
    has_remote_parent = "remote_parent" in session_columns
    plan = Plan("pre-upgrade" if has_begun_by else "recovery")

    selected = ["id", "title", "created_at", "parent_session_id", "agent_selection"]
    selected.append("remote_parent" if has_remote_parent else "NULL")
    selected.append("begun_by" if has_begun_by else "NULL")
    sessions: Dict[str, StoredSession] = {}
    for row in connection.execute(f"SELECT {', '.join(selected)} FROM sessions"):
        session_id, title, created_at, parent, agent_selection, remote_parent, begun_by = row
        selection = decoded(agent_selection)
        author = decoded(begun_by)
        sessions[session_id] = StoredSession(
            id=session_id,
            title=title or "",
            created_at=created_at,
            parent=parent,
            peer_owned=remote_parent is not None,
            begun_by=author if isinstance(author, dict) else ({} if begun_by is not None else None),
            model=selection.get("model") if isinstance(selection, dict) else None,
        )
        if begun_by is not None:
            plan.begun_by += 1

    rows: List[SubsessionRow] = []
    for activity_id, sidekick, payload in connection.execute(
        "SELECT id, session_id, payload FROM activities WHERE payload LIKE '%subsession%' "
        "ORDER BY session_id, row_order"
    ):
        stored = decoded(payload)
        if not isinstance(stored, dict) or stored.get("kind") != "subsession":
            continue
        rows.append(
            SubsessionRow(
                id=activity_id,
                sidekick=sidekick,
                target=str(stored.get("session_id", "")),
                origin=stored.get("origin") or None,
                title=str(stored.get("title") or ""),
                prompt=str(stored.get("prompt") or ""),
            )
        )

    # Which sidekick began each session: its begun_by says so where it is
    # kept, and otherwise a sidekick's own row for it does.
    began: Dict[str, str] = {}
    for session in sessions.values():
        if session.begun_by is None:
            continue
        if session.begun_by.get("kind") == "sidekick" and isinstance(session.begun_by.get("session_id"), str):
            began[session.id] = session.begun_by["session_id"]
        elif session.begun_by.get("kind") == "peer_sidekick":
            plan.standalone.append((session.id, "a paired peer's sidekick began it"))
        else:
            plan.standalone.append((session.id, "who began it cannot be read"))
    for row in rows:
        if row.origin is None and row.target not in began and sessions.get(row.target, None) is not None:
            target = sessions[row.target]
            if target.begun_by is None:
                began[row.target] = row.sidekick

    def intact(subsession_id: str, sidekick_id: str) -> Optional[str]:
        subsession, sidekick = sessions.get(subsession_id), sessions.get(sidekick_id)
        if subsession is None:
            return "it is gone"
        if subsession.parent is not None or subsession.peer_owned:
            return "it is already a subagent"
        if sidekick is None:
            return "the sidekick that began it is gone"
        if sidekick_id == subsession_id:
            return "it names itself as the sidekick that began it"
        if sidekick.parent is not None or sidekick.peer_owned:
            return "the sidekick that began it is a subagent"
        return None

    parents: Dict[str, str] = {}
    for subsession_id, sidekick_id in began.items():
        reason = intact(subsession_id, sidekick_id)
        if reason is None:
            parents[subsession_id] = sidekick_id
        elif subsession_id in sessions:
            plan.standalone.append((subsession_id, reason))
    # Sessions that began each other would make one another's parent.
    in_cycle = set()
    for start in parents:
        seen, current = set(), start
        while current in parents and current not in seen:
            seen.add(current)
            current = parents[current]
        if current == start:
            in_cycle.add(start)
    for subsession_id in sorted(in_cycle):
        del parents[subsession_id]
        plan.standalone.append((subsession_id, "it and the sidekick that began it began each other"))

    rows_for: Dict[Tuple[str, str], List[SubsessionRow]] = {}
    for row in rows:
        if row.origin is None:
            rows_for.setdefault((row.sidekick, row.target), []).append(row)
    rewritten = set()
    next_orders: Dict[str, Tuple[int, int]] = {}
    for subsession_id in sorted(parents):
        sidekick_id = parents[subsession_id]
        subsession = sessions[subsession_id]
        own_rows = rows_for.get((sidekick_id, subsession_id), [])
        if own_rows:
            for row in own_rows:
                plan.activity_rewrites.append((row.id, compact(subagent_payload(connection, subsession, row))))
                plan.count("subagent")
                rewritten.add(row.id)
        else:
            latest_turn = connection.execute(
                "SELECT id FROM turns WHERE session_id = ? ORDER BY row_order DESC LIMIT 1", (sidekick_id,)
            ).fetchone()
            if latest_turn is None:
                plan.standalone.append((subsession_id, "the sidekick that began it has no turn to show it in"))
                continue
            if sidekick_id not in next_orders:
                (row_order,) = connection.execute(
                    "SELECT COALESCE(MAX(row_order) + 1, 0) FROM activities WHERE session_id = ?", (sidekick_id,)
                ).fetchone()
                (transcript_order,) = connection.execute(
                    "SELECT COALESCE(MAX(transcript_order) + 1, 0) FROM ("
                    "SELECT transcript_order FROM messages WHERE session_id = ?1 "
                    "UNION ALL SELECT transcript_order FROM activities WHERE session_id = ?1)",
                    (sidekick_id,),
                ).fetchone()
                next_orders[sidekick_id] = (row_order, transcript_order)
            row_order, transcript_order = next_orders[sidekick_id]
            next_orders[sidekick_id] = (row_order + 1, transcript_order + 1)
            plan.activity_inserts.append(
                (
                    str(uuid.uuid4()),
                    sidekick_id,
                    latest_turn[0],
                    row_order,
                    transcript_order,
                    compact(subagent_payload(connection, subsession, None)),
                )
            )
        plan.conversions.append((subsession_id, sidekick_id))

    for subsession_id, sidekick_id in plan.conversions:
        for message_id, payload in connection.execute(
            "SELECT id, payload FROM messages WHERE session_id = ? ORDER BY row_order", (subsession_id,)
        ):
            message = decoded(payload)
            if not isinstance(message, dict) or message.get("role") != "user":
                continue
            author = message.get("author")
            if not (isinstance(author, dict) and author.get("kind") == "sidekick"):
                continue
            if author.get("session_id") != sidekick_id:
                continue
            delegation = {}
            for key, value in message.items():
                if key == "role":
                    delegation[key] = {"delegation": {"session_id": sidekick_id, "name": None}}
                elif key != "author":
                    delegation[key] = value
            plan.message_rewrites.append((message_id, compact(delegation)))
        (prompts,) = connection.execute(
            "SELECT COUNT(*) FROM prompts WHERE session_id = ?", (subsession_id,)
        ).fetchone()
        (linked,) = connection.execute(
            "SELECT COUNT(*) FROM turns WHERE session_id = ? AND prompt_id IS NOT NULL", (subsession_id,)
        ).fetchone()
        plan.prompts += prompts
        plan.unlinked_turns += linked

    for row in rows:
        if row.id in rewritten:
            continue
        target = sessions.get(row.target)
        title = row.title or (target.title if target is not None else "")
        if row.origin is not None:
            text, category = f'Started remote session "{title}" on {row.origin}', "remote"
        elif target is None:
            text, category = f'Started session "{title}" (deleted)', "deleted"
        else:
            text, category = f'Started session "{title}"', "standalone"
        plan.activity_rewrites.append((row.id, compact({"kind": "status", "text": text})))
        plan.count(category)

    if has_table(connection, "sidekick_acts"):
        (plan.sidekick_acts,) = connection.execute("SELECT COUNT(*) FROM sidekick_acts").fetchone()
    return plan


def apply_plan(connection: sqlite3.Connection, plan: Plan) -> None:
    """Writes `plan` into the transaction `connection` holds open: rows only,
    never the schema."""
    columns = columns_of(connection, "sessions")
    clear_begun_by = ", begun_by = NULL" if "begun_by" in columns else ""
    for subsession_id, sidekick_id in plan.conversions:
        connection.execute(
            "UPDATE sessions SET parent_session_id = ?, brokered = 1, settled_at = NULL, icon = NULL"
            f"{clear_begun_by} WHERE id = ?",
            (sidekick_id, subsession_id),
        )
        connection.execute("UPDATE turns SET prompt_id = NULL WHERE session_id = ?", (subsession_id,))
        connection.execute("DELETE FROM prompts WHERE session_id = ?", (subsession_id,))
    if clear_begun_by:
        connection.execute("UPDATE sessions SET begun_by = NULL WHERE begun_by IS NOT NULL")
    for activity_id, payload in plan.activity_rewrites:
        connection.execute("UPDATE activities SET payload = ? WHERE id = ?", (payload, activity_id))
    connection.executemany(
        "INSERT INTO activities (id, session_id, turn_id, row_order, transcript_order, payload) "
        "VALUES (?, ?, ?, ?, ?, ?)",
        plan.activity_inserts,
    )
    for message_id, payload in plan.message_rewrites:
        connection.execute("UPDATE messages SET payload = ? WHERE id = ?", (payload, message_id))
    if has_table(connection, "sidekick_acts"):
        connection.execute("DELETE FROM sidekick_acts")


def connect(path: Path) -> sqlite3.Connection:
    # Autocommit, so the one transaction is the one this script opens.
    return sqlite3.connect(str(path), isolation_level=None, timeout=5)


def backup_path(original: Path, stamp: str) -> Path:
    candidate = original.with_name(f"{original.name}.bak-{stamp}")
    suffix = 1
    while candidate.exists():
        suffix += 1
        candidate = original.with_name(f"{original.name}.bak-{stamp}-{suffix}")
    return candidate


def back_up_database(connection: sqlite3.Connection, database: Path, stamp: str) -> Path:
    """An online backup of the database `connection` holds, WAL and all,
    readable by no one the database itself is not."""
    path = backup_path(database, stamp)
    os.close(os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600))
    if sys.platform != "win32":
        os.chmod(path, stat.S_IMODE(os.stat(database).st_mode))
    copy = sqlite3.connect(str(path))
    try:
        connection.backup(copy)
    finally:
        copy.close()
    return path


def migrate_in_transaction(connection: sqlite3.Connection, on_pending=None) -> Plan:
    """Migrates the database `connection` holds in one `BEGIN IMMEDIATE`
    transaction, calling `on_pending` first where anything is to change, and
    checks once committed that nothing is left."""
    plan = plan_database(connection)
    if plan.is_empty():
        return plan
    if on_pending is not None:
        on_pending()
    connection.execute("BEGIN IMMEDIATE")
    try:
        plan = plan_database(connection)
        apply_plan(connection, plan)
        connection.execute("COMMIT")
    except BaseException:
        connection.execute("ROLLBACK")
        raise
    left = plan_database(connection)
    if not left.is_empty():
        raise MigrationError("rows were left unmigrated:\n" + "\n".join(left.report()))
    return plan


def migrate_database(target: Target, dry_run: bool, stamp: str) -> None:
    if not target.database.is_file():
        print(f"{target.label}: no database at {target.database}; nothing to migrate.")
        return
    if dry_run:
        scratch = tempfile.mkdtemp(prefix="shaman-migrate-")
        try:
            copy_path = Path(scratch) / DATABASE_FILE
            source = sqlite3.connect(str(target.database))
            copy = connect(copy_path)
            try:
                try:
                    source.backup(copy)
                finally:
                    source.close()
                plan = migrate_in_transaction(copy)
            finally:
                copy.close()
        finally:
            shutil.rmtree(scratch, ignore_errors=True)
        describe(target, plan, "would change")
        return
    backups: List[Path] = []
    connection = connect(target.database)
    try:
        try:
            plan = migrate_in_transaction(
                connection, lambda: backups.append(back_up_database(connection, target.database, stamp))
            )
        except MigrationError as error:
            raise MigrationError(f"{error}\nThe database was backed up to {backups[0]}" if backups else str(error))
    finally:
        connection.close()
    describe(target, plan, "changed")
    if backups:
        print(f"  backed up to {backups[0]}")


def describe(target: Target, plan: Plan, outcome: str) -> None:
    if plan.is_empty():
        print(f"{target.label} ({target.database}): nothing to migrate.")
        return
    print(f"{target.label} ({target.database}), in {plan.mode} mode, {outcome}:")
    for line in plan.report():
        print(line)


# --------------------------------------------------------------------------
# The config document
# --------------------------------------------------------------------------


class JsoncError(Exception):
    pass


class Token(NamedTuple):
    kind: str
    start: int
    end: int


_NUMBER = re.compile(r"-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?")
_KEYWORD = re.compile(r"true|false|null")


def tokenize(text: str) -> List[Token]:
    """JSONC as Shaman reads it: comments and trailing commas, nothing else
    beyond JSON."""
    tokens: List[Token] = []
    position = 0
    length = len(text)
    while position < length:
        character = text[position]
        start = position
        if character in " \t\r\n﻿":
            while position < length and text[position] in " \t\r\n﻿":
                position += 1
            tokens.append(Token("space", start, position))
        elif text.startswith("//", position):
            end = text.find("\n", position)
            position = length if end < 0 else end
            if text[position - 1 : position] == "\r":
                position -= 1
            tokens.append(Token("comment", start, position))
        elif text.startswith("/*", position):
            end = text.find("*/", position + 2)
            if end < 0:
                raise JsoncError("a block comment is never closed")
            position = end + 2
            tokens.append(Token("comment", start, position))
        elif character == '"':
            position += 1
            while True:
                if position >= length or text[position] == "\n":
                    raise JsoncError("a string is never closed")
                if text[position] == "\\":
                    position += 2
                    continue
                if text[position] == '"':
                    position += 1
                    break
                position += 1
            tokens.append(Token("string", start, position))
        elif character in "{}[]:,":
            position += 1
            tokens.append(Token(character, start, position))
        else:
            match = _NUMBER.match(text, position) or _KEYWORD.match(text, position)
            if match is None or match.end() == position:
                raise JsoncError(f"unexpected {character!r} at offset {position}")
            position = match.end()
            tokens.append(Token("literal", start, position))
    return tokens


class Node:
    def __init__(self, kind: str, start: int, end: int = -1):
        self.kind = kind
        self.start = start
        self.end = end
        self.members: List["Member"] = []


class Member(NamedTuple):
    key: str
    key_token: Token
    value: Node
    comma: Optional[Token]


class Document:
    def __init__(self, text: str):
        self.text = text
        self.tokens = tokenize(text)
        self.comments = [token for token in self.tokens if token.kind == "comment"]
        self._significant = [token for token in self.tokens if token.kind not in ("space", "comment")]
        self._index = 0
        self.root: Optional[Node] = None
        if self._significant:
            self.root = self._value()
            if self._index != len(self._significant):
                raise JsoncError("something follows the top-level value")

    def has_comment(self, start: int, end: int) -> bool:
        return any(start <= comment.start and comment.end <= end for comment in self.comments)

    def _next(self) -> Token:
        if self._index >= len(self._significant):
            raise JsoncError("the document ends early")
        token = self._significant[self._index]
        self._index += 1
        return token

    def _peek(self) -> Optional[Token]:
        return self._significant[self._index] if self._index < len(self._significant) else None

    def _value(self) -> Node:
        token = self._next()
        if token.kind in ("string", "literal"):
            return Node("scalar", token.start, token.end)
        if token.kind == "[":
            node = Node("array", token.start)
            if self._peek() is not None and self._peek().kind == "]":
                node.end = self._next().end
                return node
            while True:
                self._value()
                separator = self._next()
                if separator.kind == "]":
                    node.end = separator.end
                    return node
                if separator.kind != ",":
                    raise JsoncError("an array is missing a comma")
                if self._peek() is not None and self._peek().kind == "]":
                    node.end = self._next().end
                    return node
        if token.kind == "{":
            node = Node("object", token.start)
            while True:
                key = self._next()
                if key.kind == "}":
                    node.end = key.end
                    return node
                if key.kind != "string":
                    raise JsoncError("an object's property name is not a string")
                if self._next().kind != ":":
                    raise JsoncError("a property is missing its colon")
                value = self._value()
                separator = self._next()
                if separator.kind not in (",", "}"):
                    raise JsoncError("an object is missing a comma")
                try:
                    name = json.loads(self.text[key.start : key.end])
                except ValueError as error:
                    raise JsoncError(f"a property name is not a valid string: {error}")
                node.members.append(Member(name, key, value, separator if separator.kind == "," else None))
                if separator.kind == "}":
                    node.end = separator.end
                    return node
        raise JsoncError(f"unexpected {self.text[token.start:token.end]!r}")


def _skip_blanks(text: str, position: int) -> int:
    while position < len(text) and text[position] in " \t":
        position += 1
    return position


def _member_removal(document: Document, holder: Node, member: Member) -> List[Tuple[int, int]]:
    """The spans of `document` to delete to take `member` out of `holder`,
    leaving the separators and lines around it as tidy as a hand would."""
    text = document.text
    index = holder.members.index(member)
    start, end = member.key_token.start, member.value.end
    if member.comma is None and index > 0:
        before = holder.members[index - 1].comma
        if before is not None and not document.has_comment(before.end, start):
            # The last member takes the comma before it with it.
            after = _skip_blanks(text, end)
            if text.startswith("//", after):
                end = next(token.end for token in document.comments if token.start == after)
            return [(before.start, end)]
    deletions = []
    if member.comma is None and index > 0:
        before = holder.members[index - 1].comma
        if before is not None:
            deletions.append((before.start, before.end))
    if member.comma is not None:
        end = member.comma.end
    line_start = text.rfind("\n", 0, start) + 1
    if text[line_start:start].strip(" \t") == "" and line_start > holder.start:
        after = _skip_blanks(text, end)
        if text.startswith("//", after):
            after = next(token.end for token in document.comments if token.start == after)
        if text.startswith("\r\n", after):
            deletions.append((line_start, after + 2))
            return deletions
        if text.startswith("\n", after) or after == len(text):
            deletions.append((line_start, after + 1 if after < len(text) else after))
            return deletions
    if member.comma is not None:
        end = _skip_blanks(text, end)
    deletions.append((start, end))
    return deletions


def strip_hide_subsessions(text: str) -> Tuple[Optional[str], Optional[str]]:
    """`text` without `sidekick.hideSubsessions`, and without the `sidekick`
    group too where the setting was all it held: `(None, None)` where the
    document does not pin the setting, and `(None, warning)` where it is
    written in a way this will not edit."""
    if "hideSubsessions" not in text:
        return None, None

    def unusual(why: str) -> Tuple[Optional[str], Optional[str]]:
        return None, f"left {SETTING} in place because {why}; remove it by hand"

    try:
        document = Document(text)
    except JsoncError as error:
        return unusual(f"the document is not valid JSONC ({error})")
    root = document.root
    if root is None:
        return None, None
    if root.kind != "object":
        return unusual("the document's top level is not an object")
    groups = [member for member in root.members if member.key == "sidekick"]
    if not groups:
        return None, None
    if len(groups) > 1:
        return unusual('"sidekick" is written more than once')
    group = groups[0]
    if group.value.kind != "object":
        return unusual('"sidekick" is not an object')
    settings = [member for member in group.value.members if member.key == "hideSubsessions"]
    if not settings:
        return None, None
    if len(settings) > 1:
        return unusual('"hideSubsessions" is written more than once')
    setting = settings[0]
    if document.has_comment(setting.key_token.start, setting.value.end):
        return unusual("a comment is written inside it")
    try:
        edited = _deleted(text, _member_removal(document, group.value, setting))
        # A group left holding nothing, not even a comment, goes with the
        # setting, as the Server's own editor drops a group it emptied.
        document = Document(edited)
        group = next(member for member in document.root.members if member.key == "sidekick")
        if not group.value.members and not document.has_comment(group.key_token.start, group.value.end):
            edited = _deleted(edited, _member_removal(document, document.root, group))
            Document(edited)
    except JsoncError as error:
        return unusual(f"taking it out would leave the document invalid ({error})")
    return edited, None


def _deleted(text: str, deletions: List[Tuple[int, int]]) -> str:
    for start, end in sorted(deletions, reverse=True):
        text = text[:start] + text[end:]
    return text


def clean_config(path: Path, dry_run: bool, stamp: str) -> None:
    try:
        original = path.read_bytes()
        text = original.decode("utf-8")
    except (OSError, UnicodeDecodeError) as error:
        print(f"warning: {path}: left {SETTING} in place because the file cannot be read: {error}", file=sys.stderr)
        return
    edited, warning = strip_hide_subsessions(text)
    if warning is not None:
        print(f"warning: {path}: {warning}", file=sys.stderr)
        return
    if edited is None:
        print(f"config {path}: nothing to migrate.")
        return
    if dry_run:
        print(f"config {path}, would change:\n  {SETTING} removed")
        return
    backup = backup_path(path, stamp)
    shutil.copy2(str(path), str(backup))
    # Written in place, so the file keeps its mode, its owner, and any link
    # it is reached through.
    with open(path, "wb") as document:
        document.write(edited.encode("utf-8"))
    print(f"config {path}, changed:\n  {SETTING} removed\n  backed up to {backup}")


# --------------------------------------------------------------------------
# The command line
# --------------------------------------------------------------------------


class _Parser(argparse.ArgumentParser):
    def error(self, message: str):
        self.print_usage(sys.stderr)
        print(f"{self.prog}: error: {message}", file=sys.stderr)
        raise _UsageError()


class _UsageError(Exception):
    pass


def parser() -> argparse.ArgumentParser:
    command = _Parser(
        prog="migrate-subsessions.py",
        description="Migrate Shaman's subsessions onto brokered subagents, and strip the retired "
        f"{SETTING} setting from the active config document.",
        epilog="Stop Shaman first. Backups are written beside what changes, as <file>.bak-<UTC stamp>.",
    )
    command.add_argument("--dry-run", action="store_true", help="report what would change, changing nothing")
    where = command.add_mutually_exclusive_group()
    where.add_argument("--channel", metavar="NAME", help="the channel to migrate (default: $SHAMAN_CHANNEL, else release)")
    where.add_argument("--all-channels", action="store_true", help="migrate release and every other channel found")
    where.add_argument("--db", metavar="PATH", help="migrate this database file instead of a channel's")
    config = command.add_mutually_exclusive_group()
    config.add_argument("--config", metavar="PATH", help="clean this config document instead of the active one")
    config.add_argument("--no-config", action="store_true", help="leave every config document alone")
    return command


def main(argv: Optional[Sequence[str]] = None, environ: Optional[Mapping[str, str]] = None) -> int:
    environ = os.environ if environ is None else environ
    try:
        arguments = parser().parse_args(list(sys.argv[1:] if argv is None else argv))
    except _UsageError:
        return EXIT_USAGE
    except SystemExit as exit:
        return exit.code if isinstance(exit.code, int) else EXIT_OK
    roots = resolve_roots(environ, sys.platform, home_of(environ))

    if arguments.db is not None:
        targets = [database_target(roots, Path(arguments.db))]
    elif arguments.all_channels:
        targets = every_channel(roots)
        if not targets:
            print(f"No Shaman database beneath {roots.data_base}; nothing to migrate.")
    else:
        channel = arguments.channel or environ.get("SHAMAN_CHANNEL") or RELEASE
        if not is_channel(channel):
            print(f"error: channel {channel!r} must hold only letters, numbers, '.', '-', or '_'", file=sys.stderr)
            return EXIT_USAGE
        targets = [channel_target(roots, channel)]

    if arguments.no_config:
        config = None
    elif arguments.config is not None:
        config = Path(arguments.config)
    elif arguments.db is not None:
        config = None
    else:
        config = active_config_document(Path(roots.config_root))

    if config is not None and arguments.config is not None and not config.is_file():
        print(f"error: no config document at {config}", file=sys.stderr)
        return EXIT_USAGE

    guards: List[ChannelGuard] = []
    try:
        if not arguments.dry_run:
            refusals = []
            for target in targets:
                if target.state_dir is None:
                    print(f"warning: {target.database} lies in no channel's data directory, so whether a Shaman "
                          "server is using it cannot be told; make sure none is.", file=sys.stderr)
                    continue
                if not target.database.is_file() or not target.state_dir.is_dir():
                    continue
                guard = ChannelGuard(target.state_dir)
                guards.append(guard)
                try:
                    refusal = guard.take()
                except OSError as error:
                    refusal = f"whether a Shaman server is running cannot be told: {error}"
                if refusal is not None:
                    refusals.append(f"  {target.label}: {refusal}")
            if refusals:
                print("error: stop Shaman before migrating; nothing was changed:", file=sys.stderr)
                for refusal in refusals:
                    print(refusal, file=sys.stderr)
                return EXIT_FAILED
        stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%S")
        for target in targets:
            try:
                migrate_database(target, arguments.dry_run, stamp)
            except (MigrationError, sqlite3.Error) as error:
                print(f"error: {target.label} ({target.database}): {error}", file=sys.stderr)
                return EXIT_FAILED
        if config is not None:
            clean_config(config, arguments.dry_run, stamp)
        return EXIT_OK
    finally:
        for guard in guards:
            guard.release()


if __name__ == "__main__":
    # A path a console's code page cannot spell is escaped rather than fatal.
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(errors="backslashreplace")
    sys.exit(main())
