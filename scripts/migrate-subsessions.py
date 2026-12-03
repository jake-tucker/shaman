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
    or is (or becomes) a subagent itself, stays a standalone session.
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

Stop Shaman first: the script waits a few seconds for a stopping Shaman server
to let its channel go, and refuses to run while a server still holds any
targeted channel. To roll back, stop Shaman, put the backups back in place of
`shaman.db` (deleting any `shaman.db-wal` and `shaman.db-shm` beside it) and
the config document, and reinstall the older Shaman.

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
import time
import uuid
from pathlib import Path, PurePath, PurePosixPath, PureWindowsPath
from typing import Callable, Dict, List, Mapping, NamedTuple, Optional, Sequence, Set, Tuple

RELEASE = "release"
CHANNEL_ALPHABET = re.compile(r"[A-Za-z0-9._-]+\Z")
DATABASE_FILE = "shaman.db"
PRIMARY_CONFIG_FILE = "shaman.jsonc"
FALLBACK_CONFIG_FILE = "shaman.json"
LOCK_FILE = "server.lock"
RUNTIME_FILE = "runtime.json"
SETTING = "sidekick.hideSubsessions"
# How long a server that is stopping is given to let its channel go.
SERVER_WAIT_SECONDS = 5.0
POLL_SECONDS = 0.05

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


def resolve_roots(
    environ: Mapping[str, str], platform: str, home: str, local_app_data: Optional[str] = None
) -> Roots:
    """The roots Shaman resolves on `platform` (a `sys.platform` value) for a
    user whose home is `home`: the `dirs` crate's data and state directories,
    each overridden by `SHAMAN_DATA_DIR` and `SHAMAN_STATE_DIR`, and the config
    root `crates/shaman-managed-client/src/channel.rs` resolves. On Windows,
    `local_app_data` is the Local AppData known folder, where it is known."""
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
        local = flavour(local_app_data) if local_app_data else absolute("LOCALAPPDATA")
        data_base = (local or home_path / "AppData" / "Local") / "shaman"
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


def this_users_roots(environ: Mapping[str, str]) -> Roots:
    """The roots of the user running this, found as Shaman finds them: on
    Windows from the Profile and Local AppData known folders, as the `dirs`
    crate does, and their environment variables only where those cannot be
    read."""
    if sys.platform == "win32":
        home = known_folder(PROFILE_FOLDER) or environ.get("USERPROFILE") or str(Path.home())
        return resolve_roots(environ, sys.platform, home, known_folder(LOCAL_APP_DATA_FOLDER))
    return resolve_roots(environ, sys.platform, environ.get("HOME") or str(Path.home()))


class Target(NamedTuple):
    """One database to migrate, and the state directory of the channel whose
    server would hold it, where one is known."""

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
# Refusing to run beside a server
# --------------------------------------------------------------------------


class ChannelGuard:
    """A channel's election lock, held while this migrates it, so no server
    starts on it meanwhile; taking it fails while a server runs."""

    def __init__(self, state_dir: Path):
        self.state_dir = state_dir
        self._descriptor: Optional[int] = None
        self._locked = False

    def take(self, deadline: float) -> Optional[str]:
        """Takes the lock, waiting until `deadline` (on `time.monotonic`'s
        clock) for a server that is stopping to let it go and to end, or says
        why the channel's server is running."""
        lock = self.state_dir / LOCK_FILE
        self._descriptor = os.open(str(lock), os.O_RDWR | os.O_CREAT, 0o600)
        while not _try_lock(self._descriptor):
            if time.monotonic() >= deadline:
                return f"a Shaman server holds {lock}"
            time.sleep(POLL_SECONDS)
        self._locked = True
        descriptor = self.state_dir / RUNTIME_FILE
        while True:
            pid = _recorded_pid(descriptor)
            if pid is None or not _is_running(pid):
                return None
            if time.monotonic() >= deadline:
                return f"the process {pid} named in {descriptor} is running"
            time.sleep(POLL_SECONDS)

    def release(self) -> None:
        if self._descriptor is None:
            return
        if self._locked:
            _unlock(self._descriptor)
            self._locked = False
        os.close(self._descriptor)
        self._descriptor = None


def _recorded_pid(descriptor: Path) -> Optional[int]:
    try:
        recorded = json.loads(descriptor.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    pid = recorded.get("pid") if isinstance(recorded, dict) else None
    return pid if isinstance(pid, int) and not isinstance(pid, bool) and pid > 0 else None


PROFILE_FOLDER = "5E6C858F-0E22-4760-9AFD-DB0B3BEBF9A9"
LOCAL_APP_DATA_FOLDER = "F1B32785-6FBA-4FCF-9D55-7B8E7F157091"

if sys.platform == "win32":
    import ctypes
    import msvcrt
    from ctypes import wintypes

    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    _shell32 = ctypes.WinDLL("shell32")
    _ole32 = ctypes.WinDLL("ole32")

    class _Overlapped(ctypes.Structure):
        _fields_ = [
            ("Internal", ctypes.c_void_p),
            ("InternalHigh", ctypes.c_void_p),
            ("Offset", wintypes.DWORD),
            ("OffsetHigh", wintypes.DWORD),
            ("hEvent", wintypes.HANDLE),
        ]

    class _Guid(ctypes.Structure):
        _fields_ = [
            ("Data1", wintypes.DWORD),
            ("Data2", wintypes.WORD),
            ("Data3", wintypes.WORD),
            ("Data4", ctypes.c_ubyte * 8),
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
    _shell32.SHGetKnownFolderPath.argtypes = [
        ctypes.POINTER(_Guid),
        wintypes.DWORD,
        wintypes.HANDLE,
        ctypes.POINTER(ctypes.c_wchar_p),
    ]
    # An HRESULT restype raises OSError on failure.
    _shell32.SHGetKnownFolderPath.restype = ctypes.HRESULT
    _ole32.CoTaskMemFree.argtypes = [ctypes.c_void_p]
    _ole32.CoTaskMemFree.restype = None

    _LOCKFILE_FAIL_IMMEDIATELY = 0x1
    _LOCKFILE_EXCLUSIVE_LOCK = 0x2
    _ERROR_LOCK_VIOLATION = 33
    _ERROR_ACCESS_DENIED = 5
    _PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
    _STILL_ACTIVE = 259
    _WHOLE = 0xFFFFFFFF

    def known_folder(folder: str) -> Optional[str]:
        """The path of the known folder `folder` (a KNOWNFOLDERID), as the
        `dirs` crate reads it, or None where it cannot be read."""
        guid = _Guid.from_buffer_copy(uuid.UUID(folder).bytes_le)
        path = ctypes.c_wchar_p()
        try:
            _shell32.SHGetKnownFolderPath(ctypes.byref(guid), 0, None, ctypes.byref(path))
        except OSError:
            return None
        try:
            return path.value or None
        finally:
            _ole32.CoTaskMemFree(ctypes.cast(path, ctypes.c_void_p))

    def _try_lock(descriptor: int) -> bool:
        # The whole file, as fs2 locks it for the server.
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

    def known_folder(folder: str) -> Optional[str]:
        return None

    def _try_lock(descriptor: int) -> bool:
        # flock, as fs2 locks it for the server.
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
# Reading the database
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
    # The author who began it, `{}` where one is stored but unreadable.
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


class StoredState(NamedTuple):
    """What the database holds of subsessions, read once."""

    mode: str
    sessions: Dict[str, StoredSession]
    rows: List[SubsessionRow]
    begun_by: int
    sidekick_acts: Optional[int]


def columns_of(connection: sqlite3.Connection, table: str) -> List[str]:
    return [row[1] for row in connection.execute(f"PRAGMA table_info({table})")]


def has_table(connection: sqlite3.Connection, table: str) -> bool:
    found = connection.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", (table,))
    return found.fetchone() is not None


def read_state(connection: sqlite3.Connection) -> StoredState:
    """The sessions and the subsession rows the database holds, from either
    the schema an older server keeps or the one an upgraded server leaves."""
    session_columns = columns_of(connection, "sessions")
    if not session_columns:
        raise MigrationError("it holds no sessions table, so it is not a Shaman database")
    has_begun_by = "begun_by" in session_columns
    selected = ["id", "title", "created_at", "parent_session_id", "agent_selection"]
    selected.append("remote_parent" if "remote_parent" in session_columns else "NULL")
    selected.append("begun_by" if has_begun_by else "NULL")
    sessions: Dict[str, StoredSession] = {}
    begun_by_count = 0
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
            begun_by_count += 1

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

    sidekick_acts = None
    if has_table(connection, "sidekick_acts"):
        (sidekick_acts,) = connection.execute("SELECT COUNT(*) FROM sidekick_acts").fetchone()
    return StoredState(
        mode="pre-upgrade" if has_begun_by else "recovery",
        sessions=sessions,
        rows=rows,
        begun_by=begun_by_count,
        sidekick_acts=sidekick_acts,
    )


# --------------------------------------------------------------------------
# Deciding what becomes of each subsession
# --------------------------------------------------------------------------


class Conversion(NamedTuple):
    subsession: str
    sidekick: str


class LeftStanding(NamedTuple):
    session_id: str
    reason: str


class Rewrite(NamedTuple):
    id: str
    payload: str


class SubagentRowInsert(NamedTuple):
    id: str
    session_id: str
    turn_id: str
    row_order: int
    transcript_order: int
    payload: str


class Plan:
    """Everything a database holds still to migrate, as the writes that
    migrate it, with what each category amounts to for the report."""

    def __init__(self, mode: str):
        self.mode = mode
        self.conversions: List[Conversion] = []
        self.left_standing: List[LeftStanding] = []
        self.activity_rewrites: List[Rewrite] = []
        self.activity_inserts: List[SubagentRowInsert] = []
        self.message_rewrites: List[Rewrite] = []
        self.prompts = 0
        self.unlinked_turns = 0
        self.begun_by = 0
        self.sidekick_acts = 0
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
        for left in self.left_standing:
            lines.append(f"  session {left.session_id} stays where it is: {left.reason}")
        return lines


def who_began(state: StoredState, plan: Plan) -> Dict[str, str]:
    """The sidekick that began each session a local sidekick began: as its
    `begun_by` says where that is kept, and otherwise as a sidekick's own row
    for it says."""
    began: Dict[str, str] = {}
    for session in state.sessions.values():
        if session.begun_by is None:
            continue
        sidekick = session.begun_by.get("session_id")
        if session.begun_by.get("kind") == "sidekick" and isinstance(sidekick, str):
            began[session.id] = sidekick
        elif session.begun_by.get("kind") == "peer_sidekick":
            plan.left_standing.append(LeftStanding(session.id, "a paired peer's sidekick began it"))
        else:
            plan.left_standing.append(LeftStanding(session.id, "who began it cannot be read"))
    for row in state.rows:
        target = state.sessions.get(row.target)
        if row.origin is None and row.target not in began and target is not None and target.begun_by is None:
            began[row.target] = row.sidekick
    return began


def why_not_intact(state: StoredState, subsession_id: str, sidekick_id: str) -> Optional[str]:
    """Why the session `subsession_id` cannot become a subagent of the session
    `sidekick_id` as both stand now, or None where it can."""
    subsession, sidekick = state.sessions.get(subsession_id), state.sessions.get(sidekick_id)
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


def without_cycles(candidates: Dict[str, str], plan: Plan) -> Dict[str, str]:
    """`candidates` less every session on a cycle of sessions that began each
    other, which would otherwise each become another's parent."""
    in_cycle: Set[str] = set()
    for start in candidates:
        seen, current = set(), start
        while current in candidates and current not in seen:
            seen.add(current)
            current = candidates[current]
        if current == start:
            in_cycle.add(start)
    for subsession_id in sorted(in_cycle):
        plan.left_standing.append(LeftStanding(subsession_id, "it and the sidekick that began it began each other"))
    return {subsession: sidekick for subsession, sidekick in candidates.items() if subsession not in in_cycle}


def settle_conversions(
    connection: sqlite3.Connection,
    candidates: Dict[str, str],
    rows_for: Dict[Tuple[str, str], List[SubsessionRow]],
    plan: Plan,
) -> Dict[str, str]:
    """Which of `candidates` become subagents, judged as the database will
    stand once migrated: a subsession whose sidekick becomes a subagent
    itself stays standalone, as does one with no row in its sidekick's
    transcript and no turn of the sidekick's to add one to."""
    decided: Dict[str, bool] = {}

    def has_a_turn(session_id: str) -> bool:
        found = connection.execute("SELECT 1 FROM turns WHERE session_id = ? LIMIT 1", (session_id,))
        return found.fetchone() is not None

    def converts(subsession_id: str) -> bool:
        if subsession_id in decided:
            return decided[subsession_id]
        sidekick_id = candidates[subsession_id]
        reason = None
        if sidekick_id in candidates and converts(sidekick_id):
            reason = "the sidekick that began it becomes a subagent itself"
        elif not rows_for.get((sidekick_id, subsession_id)) and not has_a_turn(sidekick_id):
            reason = "the sidekick that began it has no turn to show it in"
        if reason is not None:
            plan.left_standing.append(LeftStanding(subsession_id, reason))
        decided[subsession_id] = reason is None
        return decided[subsession_id]

    return {subsession: sidekick for subsession, sidekick in sorted(candidates.items()) if converts(subsession)}


# --------------------------------------------------------------------------
# Planning the writes
# --------------------------------------------------------------------------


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


def plan_subagent_rows(
    connection: sqlite3.Connection,
    state: StoredState,
    converted: Dict[str, str],
    rows_for: Dict[Tuple[str, str], List[SubsessionRow]],
    plan: Plan,
) -> Set[str]:
    """Plans each converted subsession's subagent row in its sidekick's
    transcript, rewriting the subsession row there or adding one on the
    sidekick's latest turn, and answers the subsession rows rewritten."""
    rewritten: Set[str] = set()
    next_orders: Dict[str, Tuple[int, int]] = {}
    for subsession_id, sidekick_id in converted.items():
        subsession = state.sessions[subsession_id]
        own_rows = rows_for.get((sidekick_id, subsession_id), [])
        for row in own_rows:
            plan.activity_rewrites.append(Rewrite(row.id, compact(subagent_payload(connection, subsession, row))))
            plan.count("subagent")
            rewritten.add(row.id)
        if not own_rows:
            (latest_turn,) = connection.execute(
                "SELECT id FROM turns WHERE session_id = ? ORDER BY row_order DESC LIMIT 1", (sidekick_id,)
            ).fetchone()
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
                SubagentRowInsert(
                    id=str(uuid.uuid4()),
                    session_id=sidekick_id,
                    turn_id=latest_turn,
                    row_order=row_order,
                    transcript_order=transcript_order,
                    payload=compact(subagent_payload(connection, subsession, None)),
                )
            )
        plan.conversions.append(Conversion(subsession_id, sidekick_id))
    return rewritten


def plan_converted_history(connection: sqlite3.Connection, plan: Plan) -> None:
    """Plans each converted subsession's own history: its sidekick's
    messages become delegations, and its prompts go."""
    for conversion in plan.conversions:
        for message_id, payload in connection.execute(
            "SELECT id, payload FROM messages WHERE session_id = ? ORDER BY row_order", (conversion.subsession,)
        ):
            message = decoded(payload)
            if not isinstance(message, dict) or message.get("role") != "user":
                continue
            author = message.get("author")
            if not (isinstance(author, dict) and author.get("kind") == "sidekick"):
                continue
            if author.get("session_id") != conversion.sidekick:
                continue
            delegation = {}
            for key, value in message.items():
                if key == "role":
                    delegation[key] = {"delegation": {"session_id": conversion.sidekick, "name": None}}
                elif key != "author":
                    delegation[key] = value
            plan.message_rewrites.append(Rewrite(message_id, compact(delegation)))
        (prompts,) = connection.execute(
            "SELECT COUNT(*) FROM prompts WHERE session_id = ?", (conversion.subsession,)
        ).fetchone()
        (linked,) = connection.execute(
            "SELECT COUNT(*) FROM turns WHERE session_id = ? AND prompt_id IS NOT NULL", (conversion.subsession,)
        ).fetchone()
        plan.prompts += prompts
        plan.unlinked_turns += linked


def plan_status_rows(state: StoredState, rewritten: Set[str], plan: Plan) -> None:
    """Plans every subsession row no subagent row replaces as a status row
    naming the session it began."""
    for row in state.rows:
        if row.id in rewritten:
            continue
        target = state.sessions.get(row.target)
        title = row.title or (target.title if target is not None else "")
        if row.origin is not None:
            text, category = f'Started remote session "{title}" on {row.origin}', "remote"
        elif target is None:
            text, category = f'Started session "{title}" (deleted)', "deleted"
        else:
            text, category = f'Started session "{title}"', "standalone"
        plan.activity_rewrites.append(Rewrite(row.id, compact({"kind": "status", "text": text})))
        plan.count(category)


def plan_database(connection: sqlite3.Connection) -> Plan:
    """What `connection`'s database holds still to migrate, read without
    writing anything."""
    state = read_state(connection)
    plan = Plan(state.mode)
    plan.begun_by = state.begun_by
    plan.sidekick_acts = state.sidekick_acts or 0

    candidates: Dict[str, str] = {}
    for subsession_id, sidekick_id in who_began(state, plan).items():
        reason = why_not_intact(state, subsession_id, sidekick_id)
        if reason is None:
            candidates[subsession_id] = sidekick_id
        elif subsession_id in state.sessions:
            plan.left_standing.append(LeftStanding(subsession_id, reason))
    candidates = without_cycles(candidates, plan)

    rows_for: Dict[Tuple[str, str], List[SubsessionRow]] = {}
    for row in state.rows:
        if row.origin is None:
            rows_for.setdefault((row.sidekick, row.target), []).append(row)
    converted = settle_conversions(connection, candidates, rows_for, plan)
    rewritten = plan_subagent_rows(connection, state, converted, rows_for, plan)
    plan_converted_history(connection, plan)
    plan_status_rows(state, rewritten, plan)
    return plan


# --------------------------------------------------------------------------
# Migrating
# --------------------------------------------------------------------------


def apply_plan(connection: sqlite3.Connection, plan: Plan) -> None:
    """Writes `plan` into the transaction `connection` holds open: rows only,
    never the schema."""
    columns = columns_of(connection, "sessions")
    clear_begun_by = ", begun_by = NULL" if "begun_by" in columns else ""
    for conversion in plan.conversions:
        connection.execute(
            "UPDATE sessions SET parent_session_id = ?, brokered = 1, settled_at = NULL, icon = NULL"
            f"{clear_begun_by} WHERE id = ?",
            (conversion.sidekick, conversion.subsession),
        )
        connection.execute("UPDATE turns SET prompt_id = NULL WHERE session_id = ?", (conversion.subsession,))
        connection.execute("DELETE FROM prompts WHERE session_id = ?", (conversion.subsession,))
    if clear_begun_by:
        connection.execute("UPDATE sessions SET begun_by = NULL WHERE begun_by IS NOT NULL")
    for rewrite in plan.activity_rewrites:
        connection.execute("UPDATE activities SET payload = ? WHERE id = ?", (rewrite.payload, rewrite.id))
    connection.executemany(
        "INSERT INTO activities (id, session_id, turn_id, row_order, transcript_order, payload) "
        "VALUES (?, ?, ?, ?, ?, ?)",
        plan.activity_inserts,
    )
    for rewrite in plan.message_rewrites:
        connection.execute("UPDATE messages SET payload = ? WHERE id = ?", (rewrite.payload, rewrite.id))
    if has_table(connection, "sidekick_acts"):
        connection.execute("DELETE FROM sidekick_acts")


def connect(path: Path) -> sqlite3.Connection:
    # Autocommit, so the one transaction is the one this script opens.
    return sqlite3.connect(str(path), isolation_level=None, timeout=5)


def connect_read_only(database: Path) -> sqlite3.Connection:
    """A connection reading `database` that leaves nothing behind. One whose
    WAL files are absent was closed cleanly, so the file alone holds all of
    it, and it is read as it is rather than have SQLite make them."""
    uri = database.resolve().as_uri()
    sidecars = (database.with_name(database.name + suffix) for suffix in ("-wal", "-shm"))
    if any(sidecar.exists() for sidecar in sidecars):
        return sqlite3.connect(f"{uri}?mode=ro", uri=True)
    return sqlite3.connect(f"{uri}?mode=ro&immutable=1", uri=True)


def backup_path(original: Path, stamp: str) -> Path:
    candidate = original.with_name(f"{original.name}.bak-{stamp}")
    suffix = 1
    while candidate.exists():
        suffix += 1
        candidate = original.with_name(f"{original.name}.bak-{stamp}-{suffix}")
    return candidate


def back_up_database(connection: sqlite3.Connection, database: Path, stamp: str) -> Path:
    """An online backup of the database `connection` holds, WAL and all, in
    one file readable by no one the database itself is not."""
    path = backup_path(database, stamp)
    os.close(os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600))
    if sys.platform != "win32":
        os.chmod(path, stat.S_IMODE(os.stat(database).st_mode))
    copy = sqlite3.connect(str(path))
    try:
        connection.backup(copy)
        # The copy inherits WAL mode; out of it, everything is in the one file.
        (mode,) = copy.execute("PRAGMA journal_mode = DELETE").fetchone()
    finally:
        copy.close()
    if mode != "delete":
        raise MigrationError(f"the backup {path} could not be taken out of WAL mode")
    # Some SQLite builds keep an empty index beside a file that was in WAL
    # mode; nothing else has this new file open, so it goes too.
    for suffix in ("-wal", "-shm"):
        sidecar = path.with_name(path.name + suffix)
        if sidecar.exists():
            sidecar.unlink()
    return path


def migrate_in_transaction(connection: sqlite3.Connection, on_pending: Optional[Callable[[], None]] = None) -> Plan:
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
        try:
            connection.execute("ROLLBACK")
        except sqlite3.Error:
            # What failed is what to report, not that nothing was left to roll back.
            pass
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
            copy = connect(Path(scratch) / DATABASE_FILE)
            try:
                source = connect_read_only(target.database)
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
# A byte-order mark reads as whitespace, as it does to Shaman.
_BLANK = " \t\r\n\ufeff"


def tokenize(text: str) -> List[Token]:
    """JSONC as Shaman reads it: comments and trailing commas, nothing else
    beyond JSON."""
    tokens: List[Token] = []
    position = 0
    length = len(text)
    while position < length:
        character = text[position]
        start = position
        if character in _BLANK:
            while position < length and text[position] in _BLANK:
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

    def past_line_comment(self, position: int) -> int:
        """Where the blanks after `position` end, and past a line comment
        that follows them on the same line."""
        after = _skip_blanks(self.text, position)
        for comment in self.comments:
            if comment.start == after and self.text.startswith("//", after):
                return comment.end
        return after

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


def _past_newline(text: str, position: int) -> Optional[int]:
    """Past the line ending at `position`, or None where the line goes on."""
    if text.startswith("\r\n", position):
        return position + 2
    if text.startswith("\n", position):
        return position + 1
    return position if position == len(text) else None


def _member_removal(document: Document, holder: Node, member: Member) -> List[Tuple[int, int]]:
    """The spans of `document` to delete to take `member`, and anything
    written inside it, out of `holder`, leaving the separators and lines
    around it as tidy as a hand would."""
    text = document.text
    index = holder.members.index(member)
    comma_before = holder.members[index - 1].comma if index > 0 else None
    start, end = member.key_token.start, member.value.end
    deletions = []
    if member.comma is None and comma_before is not None:
        if not document.has_comment(comma_before.end, start):
            # The last member takes the comma before it with it.
            return [(comma_before.start, document.past_line_comment(end))]
        deletions.append((comma_before.start, comma_before.end))
    if member.comma is not None:
        end = member.comma.end
    line_start = text.rfind("\n", 0, start) + 1
    if text[line_start:start].strip(" \t") == "":
        line_end = _past_newline(text, document.past_line_comment(end))
        if line_end is not None:
            deletions.append((line_start, line_end))
            return deletions
    if member.comma is not None:
        end = _skip_blanks(text, end)
    deletions.append((start, end))
    return deletions


def _deleted(text: str, deletions: List[Tuple[int, int]]) -> str:
    for start, end in sorted(deletions, reverse=True):
        text = text[:start] + text[end:]
    return text


def strip_hide_subsessions(text: str) -> Tuple[Optional[str], Optional[str]]:
    """`text` without `sidekick.hideSubsessions`, and without the `sidekick`
    group too, comments and all, where the setting was all it held:
    `(None, None)` where the document does not pin the setting, and
    `(None, warning)` where it is written in a way this will not edit."""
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
    if len(group.value.members) == 1:
        # Nothing would be left of the group but what was written about the
        # setting, and a `sidekick` group the server knows nothing of would
        # be reported at every start.
        deletions = _member_removal(document, root, group)
    else:
        deletions = _member_removal(document, group.value, setting)
    edited = _deleted(text, deletions)
    try:
        Document(edited)
    except JsoncError as error:
        return unusual(f"taking it out would leave the document invalid ({error})")
    return edited, None


def clean_config(path: Path, dry_run: bool, stamp: str) -> None:
    try:
        text = path.read_bytes().decode("utf-8")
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


class _UsageError(Exception):
    pass


class _Parser(argparse.ArgumentParser):
    def error(self, message: str):
        self.print_usage(sys.stderr)
        print(f"{self.prog}: error: {message}", file=sys.stderr)
        raise _UsageError()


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


def refusals_to_run(targets: List[Target], guards: List[ChannelGuard], server_wait: float) -> List[str]:
    """Takes every targeted channel's lock into `guards`, giving a stopping
    server `server_wait` seconds in all, and answers why each channel still
    held cannot be migrated."""
    deadline = time.monotonic() + server_wait
    refusals = []
    for target in targets:
        if target.state_dir is None:
            print(
                f"warning: {target.database} lies in no channel's data directory, so whether a Shaman "
                "server is using it cannot be told; make sure none is.",
                file=sys.stderr,
            )
            continue
        if not target.database.is_file() or not target.state_dir.is_dir():
            continue
        guard = ChannelGuard(target.state_dir)
        guards.append(guard)
        try:
            refusal = guard.take(deadline)
        except OSError as error:
            refusal = f"whether a Shaman server is running cannot be told: {error}"
        if refusal is not None:
            refusals.append(f"  {target.label}: {refusal}")
    return refusals


def main(
    argv: Optional[Sequence[str]] = None,
    environ: Optional[Mapping[str, str]] = None,
    server_wait: float = SERVER_WAIT_SECONDS,
) -> int:
    environ = os.environ if environ is None else environ
    try:
        arguments = parser().parse_args(list(sys.argv[1:] if argv is None else argv))
    except _UsageError:
        return EXIT_USAGE
    except SystemExit as stopped:
        return stopped.code if isinstance(stopped.code, int) else EXIT_OK
    roots = this_users_roots(environ)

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
        if not config.is_file():
            print(f"error: no config document at {config}", file=sys.stderr)
            return EXIT_USAGE
    elif arguments.db is not None:
        config = None
    else:
        config = active_config_document(Path(roots.config_root))

    guards: List[ChannelGuard] = []
    try:
        if not arguments.dry_run:
            refusals = refusals_to_run(targets, guards, server_wait)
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
