use draugr_time_core::Storage;
use draugr_time_daemon::{Shared, Tracker};
use draugr_time_watchers::{MockWatcher, WatcherError, WindowInfo};

fn window(app: &str) -> WindowInfo {
    WindowInfo {
        app: app.into(),
        app_name: app.into(),
        title: format!("{app} title"),
        pid: Some(1),
    }
}

#[test]
fn ten_minute_scenario_records_changes_away_and_return() {
    let shared = Shared::new(Storage::open_in_memory().unwrap(), "test-token".into(), 300);
    let mut tracker = Tracker::new(shared.clone());
    let mut watcher = MockWatcher::new(Some(window("editor")), 0);
    for second in 0..=600 {
        watcher.window = Ok(Some(window(if second < 120 {
            "editor"
        } else {
            "browser"
        })));
        watcher.idle = Ok(if (180..540).contains(&second) {
            (second - 180) as u64
        } else {
            0
        });
        tracker
            .poll_once(second * 1_000, &watcher, &watcher)
            .unwrap();
    }
    let storage = shared.storage.lock().unwrap();
    let afk = storage.events(Some("afk"), 0, 601_000).unwrap();
    assert_eq!(afk.len(), 3);
    assert_eq!(afk[0].data["status"], "active");
    assert_eq!((afk[1].start_ts, afk[1].end_ts), (481_000, 540_000));
    assert_eq!(afk[1].data["status"], "away");
    let windows = storage.events(Some("window"), 0, 601_000).unwrap();
    assert_eq!(windows.len(), 3);
    assert_eq!((windows[0].start_ts, windows[0].end_ts), (0, 120_000));
    assert_eq!((windows[1].start_ts, windows[1].end_ts), (120_000, 481_000));
    assert_eq!((windows[2].start_ts, windows[2].end_ts), (540_000, 600_000));
}

#[test]
fn pause_gap_is_not_recorded_and_resume_starts_a_new_interval() {
    let shared = Shared::new(Storage::open_in_memory().unwrap(), "token".into(), 300);
    let mut tracker = Tracker::new(shared.clone());
    let watcher = MockWatcher::new(Some(window("editor")), 0);
    tracker.poll_once(0, &watcher, &watcher).unwrap();
    tracker.poll_once(1_000, &watcher, &watcher).unwrap();
    shared.pause(1_500, None).unwrap();
    tracker.poll_once(2_000, &watcher, &watcher).unwrap();
    shared.resume();
    tracker.poll_once(3_000, &watcher, &watcher).unwrap();
    tracker.poll_once(4_000, &watcher, &watcher).unwrap();
    let events = shared
        .storage
        .lock()
        .unwrap()
        .events(Some("window"), 0, 5_000)
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!((events[0].start_ts, events[0].end_ts), (0, 1_500));
    assert_eq!((events[1].start_ts, events[1].end_ts), (3_000, 4_000));
}

#[test]
fn pause_and_resume_between_ticks_still_breaks_the_interval() {
    let shared = Shared::new(Storage::open_in_memory().unwrap(), "token".into(), 300);
    let mut tracker = Tracker::new(shared.clone());
    let watcher = MockWatcher::new(Some(window("editor")), 0);
    tracker.poll_once(0, &watcher, &watcher).unwrap();
    tracker.poll_once(1_000, &watcher, &watcher).unwrap();
    shared.pause(1_200, None).unwrap();
    shared.resume();
    tracker.poll_once(2_000, &watcher, &watcher).unwrap();
    tracker.poll_once(3_000, &watcher, &watcher).unwrap();
    let events = shared
        .storage
        .lock()
        .unwrap()
        .events(Some("window"), 0, 4_000)
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].end_ts, 1_200);
    assert_eq!(events[1].start_ts, 2_000);
}

#[test]
fn missing_backend_is_visible_and_does_not_record_false_activity() {
    let shared = Shared::new(Storage::open_in_memory().unwrap(), "token".into(), 300);
    let mut tracker = Tracker::new(shared.clone());
    let mut watcher = MockWatcher::new(None, 0);
    watcher.window = Err(WatcherError::Unsupported("install compositor extension"));
    watcher.idle = Err(WatcherError::Unsupported("idle protocol unavailable"));
    tracker.poll_once(0, &watcher, &watcher).unwrap();
    assert_eq!(shared.status().state, "error");
    assert!(shared
        .status()
        .backends
        .iter()
        .all(|backend| backend.state == "unsupported"));
    assert!(shared
        .storage
        .lock()
        .unwrap()
        .events(None, 0, 1_000)
        .unwrap()
        .is_empty());
}

#[test]
fn sleep_gap_is_not_counted_as_work_and_timed_pause_expires() {
    let shared = Shared::new(Storage::open_in_memory().unwrap(), "token".into(), 5);
    let mut tracker = Tracker::new(shared.clone());
    let watcher = MockWatcher::new(Some(window("editor")), 0);
    tracker.poll_once(0, &watcher, &watcher).unwrap();
    tracker.poll_once(1_000, &watcher, &watcher).unwrap();
    tracker.poll_once(60_000, &watcher, &watcher).unwrap();
    tracker.poll_once(61_000, &watcher, &watcher).unwrap();
    shared.pause(61_000, Some(1_000)).unwrap();
    tracker.poll_once(63_000, &watcher, &watcher).unwrap();
    assert_eq!(shared.status().state, "tracking");
    let events = shared
        .storage
        .lock()
        .unwrap()
        .events(Some("window"), 0, 64_000)
        .unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].end_ts, 1_000);
    assert_eq!(events[1].start_ts, 60_000);
}

#[test]
fn pause_and_shutdown_persist_the_overlay_and_stop_further_sampling() {
    let path = std::env::temp_dir().join(format!("draugr-flush-{}.sqlite", uuid::Uuid::new_v4()));
    let shared = Shared::new(Storage::open(&path).unwrap(), "test".into(), 300);
    let mut tracker = Tracker::new(shared.clone());
    let watcher = MockWatcher::new(Some(window("editor")), 0);
    for now in [1000, 2000] {
        tracker.poll_once(now, &watcher, &watcher).unwrap();
    }
    shared.pause(2000, None).unwrap();
    assert_eq!(
        Storage::open(&path)
            .unwrap()
            .events(Some("window"), 0, 10_000)
            .unwrap()[0]
            .end_ts,
        2000
    );
    tracker.poll_once(2000, &watcher, &watcher).unwrap();
    shared.resume();
    for now in [3000, 4000] {
        tracker.poll_once(now, &watcher, &watcher).unwrap();
    }
    shared.shutdown().unwrap();
    tracker.poll_once(5000, &watcher, &watcher).unwrap();
    let storage = Storage::open(&path).unwrap();
    let events = storage.events(Some("window"), 0, 10_000).unwrap();
    assert_eq!(events.last().unwrap().end_ts, 4000);
    drop(storage);
    drop(tracker);
    drop(shared);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn shutdown_notification_handles_a_signal_before_the_waiter_starts() {
    let shared = Shared::new(Storage::open_in_memory().unwrap(), "test".into(), 300);
    shared.shutdown().unwrap();
    tokio::time::timeout(
        std::time::Duration::from_millis(100),
        shared.wait_for_shutdown(),
    )
    .await
    .unwrap();
}

#[test]
fn rules_tag_observed_active_time_but_never_away_pause_or_gaps() {
    use draugr_time_core::Collection;
    use serde_json::json;
    let shared = Shared::new(Storage::open_in_memory().unwrap(), "token".into(), 300);
    {
        let mut db = shared.storage.lock().unwrap();
        db.put(Collection::Tags, None, json!({"name":"Work"}))
            .unwrap();
        db.put(
            Collection::Rules,
            None,
            json!({"field":"app","pattern":"editor","tag_id":1}),
        )
        .unwrap();
    }
    let mut tracker = Tracker::new(shared.clone());
    let watcher = MockWatcher::new(Some(window("editor")), 0);
    for ts in [0, 1000, 2000] {
        tracker.poll_once(ts, &watcher, &watcher).unwrap();
    }
    shared.pause(2000, None).unwrap();
    tracker.poll_once(3000, &watcher, &watcher).unwrap();
    shared.resume();
    for ts in [4000, 5000, 9000, 10000] {
        tracker.poll_once(ts, &watcher, &watcher).unwrap();
    }
    let db = shared.storage.lock().unwrap();
    let ranges = db.tag_ranges(0, 11000).unwrap();
    assert_eq!(
        ranges.iter().map(|r| r.end_ts - r.start_ts).sum::<i64>(),
        4000
    );
    assert!(ranges
        .iter()
        .all(|r| r.end_ts <= 2000 || r.start_ts >= 4000 && r.end_ts <= 5000 || r.start_ts >= 9000));
    assert_eq!(ranges.len(), 3, "continuous auto tags merge");
}

fn restarted(dir: &std::path::Path, now: i64) -> (Shared, bool) {
    let shared = Shared::new(Storage::open_in_memory().unwrap(), "token".into(), 300);
    shared.set_pause_file(dir.join("pause.json"));
    let restored = shared.restore_pause(now).unwrap();
    (shared, restored)
}

#[test]
fn timed_pause_continues_after_restart_and_ends_at_the_original_time() {
    let dir = tempfile::tempdir().unwrap();
    let (first, _) = restarted(dir.path(), 0);
    first.pause(10_000, Some(60_000)).unwrap();
    drop(first);
    let (second, restored) = restarted(dir.path(), 20_000);
    assert!(restored);
    let status = second.status();
    assert_eq!(status.state, "paused");
    assert_eq!(status.paused_until, Some(70_000));
    let mut tracker = Tracker::new(second.clone());
    let watcher = MockWatcher::new(Some(window("editor")), 0);
    tracker.poll_once(30_000, &watcher, &watcher).unwrap();
    assert_eq!(second.status().state, "paused");
    let windows = |shared: &Shared| {
        shared
            .storage
            .lock()
            .unwrap()
            .events(Some("window"), 0, 200_000)
            .unwrap()
    };
    assert!(windows(&second).is_empty());
    tracker.poll_once(70_000, &watcher, &watcher).unwrap();
    assert_eq!(second.status().state, "tracking");
    assert!(!dir.path().join("pause.json").exists());
    let (third, restored) = restarted(dir.path(), 71_000);
    assert!(!restored);
    assert_ne!(third.status().state, "paused");
}

#[test]
fn expired_resumed_and_untimed_pauses_do_not_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (shared, _) = restarted(dir.path(), 0);
    shared.pause(0, Some(5_000)).unwrap();
    let (later, restored) = restarted(dir.path(), 5_000);
    assert!(!restored);
    assert_eq!(later.status().paused_until, None);
    assert!(!dir.path().join("pause.json").exists());

    shared.pause(6_000, Some(60_000)).unwrap();
    shared.resume();
    assert!(!restarted(dir.path(), 7_000).1);

    shared.pause(8_000, Some(60_000)).unwrap();
    shared.pause(9_000, None).unwrap();
    assert!(!restarted(dir.path(), 10_000).1);
}

#[test]
fn extending_a_pause_moves_the_saved_end() {
    let dir = tempfile::tempdir().unwrap();
    let (shared, _) = restarted(dir.path(), 0);
    shared.pause(0, Some(300_000)).unwrap();
    shared.pause(1_000, Some(299_000 + 900_000)).unwrap();
    let (later, restored) = restarted(dir.path(), 400_000);
    assert!(restored);
    assert_eq!(later.status().paused_until, Some(1_200_000));
}

#[test]
fn unreadable_pause_file_keeps_recording() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pause.json"), b"not json").unwrap();
    assert!(!restarted(dir.path(), 0).1);
}

#[test]
fn tracking_recovers_when_wall_clock_moves_backwards() {
    for restart in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("activity.sqlite");
        let shared = Shared::new(Storage::open(&path).unwrap(), "test-token".into(), 300);
        let mut tracker = Tracker::new(shared.clone());
        let watcher = MockWatcher::new(Some(window("editor")), 0);
        for ts in [10_801_000, 10_802_000] {
            tracker.poll_once(ts, &watcher, &watcher).unwrap();
        }
        let shared = if restart {
            shared.storage.lock().unwrap().flush().unwrap();
            Shared::new(Storage::open(&path).unwrap(), "test-token".into(), 300)
        } else {
            shared
        };
        let mut tracker = Tracker::new(shared.clone());
        for ts in [2_000, 3_000] {
            tracker.poll_once(ts, &watcher, &watcher).unwrap();
        }
        assert_eq!(shared.status().state, "tracking");
        assert_eq!(shared.status().updated_ts, 3_000);
        assert!(shared.status().error.is_none());
        let backup = shared.status().clock_recovery_backup.unwrap();
        let saved = Storage::open(&backup).unwrap();
        assert_eq!(
            saved.last_event("window").unwrap().unwrap().end_ts,
            10_802_000
        );
        let storage = shared.storage.lock().unwrap();
        for bucket in ["computer", "window", "afk"] {
            let events = storage.events(Some(bucket), 0, 20_000_000).unwrap();
            assert!(events.iter().all(|event| event.end_ts <= 3000));
            assert_eq!(storage.last_event(bucket).unwrap().unwrap().end_ts, 3000);
        }
    }
}

#[test]
fn clock_rollback_preserves_pause_duration_and_clears_stale_error() {
    let folder = tempfile::tempdir().unwrap();
    let shared = Shared::new(
        Storage::open(folder.path().join("activity.sqlite")).unwrap(),
        "test".into(),
        300,
    );
    let mut tracker = Tracker::new(shared.clone());
    let watcher = MockWatcher::new(Some(window("editor")), 0);
    tracker.poll_once(10_000, &watcher, &watcher).unwrap();
    shared.pause(11_000, Some(5000)).unwrap();
    shared.control.lock().unwrap().status.error = Some("previous failure".into());
    tracker.poll_once(1000, &watcher, &watcher).unwrap();
    assert_eq!(shared.status().state, "paused");
    assert_eq!(shared.status().paused_until, Some(6000));
    assert!(shared.status().error.is_none());
    tracker.poll_once(6000, &watcher, &watcher).unwrap();
    assert_eq!(shared.status().state, "tracking");
    assert!(shared.status().paused_until.is_none());
}

#[test]
fn pause_and_stop_recover_before_the_next_sampling_tick() {
    for stop in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let shared = Shared::new(
            Storage::open(folder.path().join("activity.sqlite")).unwrap(),
            "test".into(),
            300,
        );
        let mut tracker = Tracker::new(shared.clone());
        let watcher = MockWatcher::new(Some(window("editor")), 0);
        tracker.poll_once(10_000, &watcher, &watcher).unwrap();
        if stop {
            shared.stop_recording(1000).unwrap();
            shared.begin_recording(2000).unwrap();
        } else {
            shared.pause(1000, None).unwrap();
            shared.resume();
        }
        tracker.poll_once(2000, &watcher, &watcher).unwrap();
        tracker.poll_once(3000, &watcher, &watcher).unwrap();
        assert_eq!(shared.status().state, "tracking");
        assert!(shared.status().clock_recovery_backup.is_some());
    }
}

#[test]
fn restart_recovers_legacy_history_without_computer_events() {
    let folder = tempfile::tempdir().unwrap();
    let mut storage = Storage::open(folder.path().join("activity.sqlite")).unwrap();
    storage
        .record_interval(
            "afk",
            &serde_json::json!({"status":"active"}),
            10_000,
            11_000,
        )
        .unwrap();
    let shared = Shared::new(storage, "test".into(), 300);
    shared.begin_recording(1000).unwrap();
    let mut tracker = Tracker::new(shared.clone());
    let watcher = MockWatcher::new(Some(window("editor")), 0);
    tracker.poll_once(1000, &watcher, &watcher).unwrap();
    tracker.poll_once(2000, &watcher, &watcher).unwrap();
    assert_eq!(shared.status().state, "tracking");
    assert!(shared.status().clock_recovery_backup.is_some());
}

#[test]
fn corrected_pause_deadline_survives_another_restart() {
    for restart_before_correction in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("activity.sqlite");
        let pause = folder.path().join("pause.json");
        let shared = Shared::new(Storage::open(&path).unwrap(), "test".into(), 300);
        shared.set_pause_file(pause.clone());
        let mut tracker = Tracker::new(shared.clone());
        let watcher = MockWatcher::new(Some(window("editor")), 0);
        tracker.poll_once(10_000, &watcher, &watcher).unwrap();
        shared.pause(11_000, Some(5000)).unwrap();
        if restart_before_correction {
            let next = Shared::new(Storage::open(&path).unwrap(), "test".into(), 300);
            next.set_pause_file(pause.clone());
            next.begin_recording(1000).unwrap();
            assert!(next.restore_pause(1000).unwrap());
            assert_eq!(next.status().paused_until, Some(6000));
        } else {
            tracker.poll_once(1000, &watcher, &watcher).unwrap();
        }
        let next = Shared::new(Storage::open(&path).unwrap(), "test".into(), 300);
        next.set_pause_file(pause);
        assert!(next.restore_pause(2000).unwrap());
        assert_eq!(next.status().paused_until, Some(6000));
    }
}

#[test]
fn unavailable_api_does_not_block_recording_or_allow_another_recorder() {
    use draugr_time_daemon::{now_ms, service};
    let busy = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = busy.local_addr().unwrap().port().to_string();
    for setting in [port.as_str(), "off", "0", "65536", "bad"] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("api-port"), setting).unwrap();
        let (shared, server) = service::start(dir.path(), 300, false).unwrap();
        assert_eq!(shared.api_error.is_none(), setting == "off");
        if setting == port {
            assert!(shared.api_error.as_ref().unwrap().contains(&port));
        }
        assert!(!dir.path().join("api-token").exists());
        assert!(service::start(dir.path(), 300, false).is_err());
        let watcher = MockWatcher::new(Some(window("editor")), 0);
        let mut tracker = Tracker::new(shared.clone());
        let now = now_ms();
        tracker.poll_once(now, &watcher, &watcher).unwrap();
        assert!(shared
            .storage
            .lock()
            .unwrap()
            .last_event("window")
            .unwrap()
            .is_some());
        shared.shutdown().unwrap();
        server.join().unwrap().unwrap();
    }
}
