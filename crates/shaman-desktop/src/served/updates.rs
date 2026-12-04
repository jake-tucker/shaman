//! The window following this machine's Server's updater against a real Server in this process (ADR-0099,
//! ADR-0100): the reader applies a staged update from the band's pill, which the Server hands the helper of as the
//! platform spawns it; a rollback's Notice the Server leaves stands in the notice strip with its log, raised by one
//! window alone; and once the Server answers as the build an apply moved to, the window quits for it.
//!
//! The release the Server finds is published by a release server of the test's own on loopback, signed by a key made
//! for it (`tests/support/release.rs`). A rollback is not run here: the Server's apply helper and its health gate are
//! the root package's, run end to end by its `apply_update` tests; the Notice it leaves is seeded as the Server keeps
//! it.

use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shaman::protocol::update::{
    APPLY_JOURNAL_FILE, APPLY_LOCK_FILE, ApplyJournal, ApplyPhase, InstallKind, RollbackNotice,
    UpdateState,
};
use shaman::updater::ReleaseSource;

use super::{Served, TestServer, runtime};
use crate::testing::{Opening, find, press, text_of};

#[path = "../../tests/support/release.rs"]
mod release;

use release::{RUNNING, Release, TARGET, access};

/// The release the tests' Servers follow, published, and where it is published.
fn published() -> (Release, String) {
    let release = Release::new();
    let base = release.serve();
    (release, base)
}

#[test]
fn the_reader_applies_a_staged_update_from_the_band_and_the_server_hands_it_to_the_helper() {
    let runtime = runtime();
    let (release, base) = published();
    let install = tempfile::tempdir().expect("an install directory");
    let launched = Arc::new(Mutex::new(Vec::new()));
    let updates = access(
        ReleaseSource::served_at(&base, vec![release.key.trusted_key()]),
        install.path(),
        launched.clone(),
    );
    let server = runtime.block_on(TestServer::start_updating(
        "desktop-served-update-apply",
        updates,
        |_| {},
    ));
    let mut served = Served::on(&server);
    served.until("the updater is heard", |rt| {
        rt.state.model.update().snapshot().map(|_| ())
    });
    served.rt.update(|window, _| window.check_for_update());
    served.until("the pill says the update is ready", |rt| {
        find(rt, "update-pill-words").and_then(|_| {
            (text_of(rt, "update-pill-words") == format!("Update {TARGET}")).then_some(())
        })
    });

    press(&mut served.rt, "update-pill");
    press(&mut served.rt, "update-popover-update");
    served.until("the confirmation stands", |rt| {
        find(rt, "update-confirm-apply").map(|_| ())
    });
    press(&mut served.rt, "update-confirm-apply");
    served.until("the Server says the apply is under way", |rt| {
        matches!(
            rt.state.model.update().snapshot().map(|snapshot| &snapshot.state),
            Some(UpdateState::Applying { target_version }) if target_version == TARGET
        )
        .then_some(())
    });
    assert_eq!(
        text_of(&served.rt, "update-applying-title"),
        format!("Updating Shaman to {TARGET}…")
    );
    let handoff = server.data.join("updates").join("handoff.json");
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&handoff).expect("the handoff stands"))
            .expect("the handoff is JSON");
    assert_eq!(
        written["caller_spawn"],
        serde_json::Value::Bool(cfg!(target_os = "macos")),
        "the window asks to spawn the helper itself on macOS alone"
    );
    if cfg!(target_os = "macos") {
        assert!(launched.lock().unwrap().is_empty(), "the window spawns it");
    } else {
        served.until("the Server launches the helper", |_| {
            (!launched.lock().unwrap().is_empty()).then_some(())
        });
        assert_eq!(launched.lock().unwrap()[0], handoff);
    }

    served.close();
    runtime
        .block_on(server.server.shutdown())
        .expect("the Server stops");
}

#[test]
fn a_rollback_the_server_left_stands_in_the_notice_strip_of_one_window_with_its_log() {
    let runtime = runtime();
    let log = tempfile::tempdir()
        .expect("a state directory")
        .path()
        .join("update.log");
    let notice = RollbackNotice {
        id: uuid::Uuid::new_v4(),
        attempted_version: TARGET.to_owned(),
        restored_version: RUNNING.to_owned(),
        reason: format!("v{TARGET} did not answer /health in time"),
        log_path: log.clone(),
    };
    let install = tempfile::tempdir().expect("an install directory");
    // Nothing is published: the Server never checks within the test.
    let updates = access(
        ReleaseSource::served_at("http://127.0.0.1:1", Vec::new()),
        install.path(),
        Arc::default(),
    );
    let server = runtime.block_on(TestServer::start_updating(
        "desktop-served-update-rollback",
        updates,
        |data| {
            // As a rolled-back apply leaves it for the next Client to claim.
            let updates = data.join("updates");
            std::fs::create_dir_all(&updates).expect("the updates directory");
            std::fs::write(
                updates.join("state.json"),
                serde_json::to_vec(&serde_json::json!({ "pending_rollback_notice": notice }))
                    .unwrap(),
            )
            .expect("the updater's state");
        },
    ));

    let mut first = Served::on(&server);
    let said = format!("Update to v{TARGET} failed and was rolled back to v{RUNNING}.");
    first.until("the window raises the rollback's Notice", |rt| {
        find(rt, "notice-strip-text")
            .and_then(|_| (text_of(rt, "notice-strip-text") == said).then_some(()))
    });
    assert_eq!(text_of(&first.rt, "notice-strip-action"), "Show log");
    press(&mut first.rt, "notice-strip-action");
    assert_eq!(first.recorded.revealed.borrow().as_slice(), [log]);
    first.until("the Server says the Notice is claimed", |rt| {
        rt.state
            .model
            .update()
            .snapshot()
            .is_some_and(|snapshot| snapshot.rollback_notice.is_none())
            .then_some(())
    });

    let mut second = Served::on(&server);
    second.until("the second window reads how the updater stands", |rt| {
        rt.state.model.update().snapshot().map(|_| ())
    });
    assert!(
        find(&second.rt, "notice-strip-text").is_none(),
        "claimed once"
    );

    first.close();
    second.close();
    runtime
        .block_on(server.server.shutdown())
        .expect("the Server stops");
}

#[test]
fn the_window_quits_for_the_build_an_apply_moved_to_once_its_server_answers_as_it() {
    let runtime = runtime();
    let carrying = tempfile::tempdir().expect("a directory the window's shaman stands in");
    let carried = carrying
        .path()
        .join(format!("shaman{}", std::env::consts::EXE_SUFFIX));
    let this = std::env::current_exe().expect("this executable");
    if std::fs::hard_link(&this, &carried).is_err() {
        std::fs::copy(&this, &carried).expect("carry this executable");
    }
    let server = runtime.block_on(TestServer::start("desktop-served-update-handover"));
    let mut served = Served::carrying(
        &server,
        Opening::new().on(server.channel).open(),
        Duration::from_millis(5),
        carried.clone(),
    );
    served.until("the window attaches", |rt| {
        rt.state.model.settings_received().then_some(())
    });

    // The test stands in for the apply's helper: its journal written and its lock held while it runs.
    let updates = server.client_config().data_dir().join("updates");
    std::fs::create_dir_all(&updates).expect("the updates directory");
    let lock = std::fs::File::create(updates.join(APPLY_LOCK_FILE)).expect("the apply lock");
    lock.lock().expect("hold the apply lock");
    std::fs::write(
        updates.join(APPLY_JOURNAL_FILE),
        serde_json::to_vec(&ApplyJournal {
            from_version: RUNNING.to_owned(),
            target_version: TARGET.to_owned(),
            phase: ApplyPhase::Replacing,
            install_kind: InstallKind::Desktop,
            started_at: shaman::protocol::SessionTimestamp(0),
            replacements: Vec::new(),
            db_backup_path: None,
            target_identity: None,
            new_server: Default::default(),
            db_existed: None,
            rollback_notice: None,
        })
        .unwrap(),
    )
    .expect("the journal");
    // The swap: the window's shaman set aside, another build put in its place.
    let new_build = another_build(&this, carrying.path());
    let build =
        shaman::build_identity::for_executable(&new_build).expect("the new build's identity");
    std::fs::rename(&carried, carrying.path().join("shaman.old")).expect("set the old build aside");
    std::fs::rename(&new_build, &carried).expect("put the new build in place");

    // The old Server stops as the helper stops it. The window's loop runs on while no Server answers, so it reads
    // the journal the helper left and watches the apply before the new build's Server starts in its place: a test
    // that held the window still across the replacement would land the loss and the new build's answer at once.
    let stopped = runtime.block_on(server.stop_for_replacement());
    served.until("the window watches the apply its journal tells of", |rt| {
        rt.state.model.update().apply().map(|_| ())
    });
    let server = runtime.block_on(TestServer::start_as_build(stopped, build, &carried));
    let quits = served.recorded.quits.clone();
    served.until("the window quits for the new build", |_| {
        (*quits.borrow() >= 1).then_some(())
    });
    assert_eq!(*quits.borrow(), 1, "once");
    assert!(
        served.rt.state.model.update().apply().is_some(),
        "the window watched the apply its journal told of"
    );
    assert!(
        find(&served.rt, "update-applying").is_some(),
        "the overlay stands while the window goes"
    );

    drop(lock);
    served.close();
    runtime
        .block_on(server.server.shutdown())
        .expect("the Server stops");
}

/// A copy of the executable at `original` in `directory` carrying another build marker: copied by the file system,
/// which clones it where it can, and the marker alone rewritten in place, never the whole read into memory.
/// Re-signed on macOS, where a patched executable's signature no longer holds.
fn another_build(original: &Path, directory: &Path) -> PathBuf {
    let identity = shaman::build_identity::for_executable(original).expect("a build identity");
    let id = uuid::Uuid::parse_str(
        identity
            .strip_prefix("shaman-build-v1:")
            .expect("this executable carries a build marker"),
    )
    .unwrap();
    let mut needle = b"SHAMAN_BUILD_ID1".to_vec();
    needle.extend_from_slice(id.as_bytes());
    let path = directory.join(format!("new{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(original, &path).expect("copy this executable");
    let at = position(&path, &needle).expect("the build marker is in the executable");
    let mut patched = *id.as_bytes();
    for byte in &mut patched {
        *byte ^= 0x5a;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open the copy");
    file.seek(SeekFrom::Start(at + 16)).unwrap();
    file.write_all(&patched).unwrap();
    drop(file);
    #[cfg(target_os = "macos")]
    {
        let signed = std::process::Command::new("codesign")
            .args(["--force", "--sign", "-"])
            .arg(&path)
            .output()
            .expect("codesign");
        assert!(signed.status.success(), "{signed:?}");
    }
    path
}

/// Where `needle` first stands in the file at `path`, read a chunk at a time.
fn position(path: &Path, needle: &[u8]) -> Option<u64> {
    let mut reader = BufReader::new(std::fs::File::open(path).ok()?);
    let mut window = Vec::new();
    let mut chunk = vec![0; 1 << 20];
    let mut offset = 0u64;
    loop {
        let read = reader.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        window.extend_from_slice(&chunk[..read]);
        if let Some(found) = window
            .windows(needle.len())
            .position(|candidate| candidate == needle)
        {
            return Some(offset + found as u64);
        }
        let keep = needle.len() - 1;
        let drop = window.len().saturating_sub(keep);
        offset += drop as u64;
        window.drain(..drop);
    }
}
