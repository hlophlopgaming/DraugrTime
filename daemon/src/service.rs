use crate::{now_ms, paths, Shared, Tracker};
use draugr_time_core::Storage;
use draugr_time_watchers::{IdleWatcher, NativeWatcher, WatcherError, WindowInfo, WindowWatcher};
use std::{
    error::Error,
    fs::{self, File},
    io::{self, Write},
    net::{Ipv4Addr, TcpListener},
    path::Path,
    thread::JoinHandle,
    time::{Duration, Instant},
};

struct Unavailable(WatcherError);
impl WindowWatcher for Unavailable {
    fn active_window(&self) -> Result<Option<WindowInfo>, WatcherError> {
        Err(self.0.clone())
    }
}
impl IdleWatcher for Unavailable {
    fn idle_seconds(&self) -> Result<u64, WatcherError> {
        Err(self.0.clone())
    }
}

struct Api {
    listener: TcpListener,
    _endpoint: File,
}

fn bind_api(directory: &Path, fixture: bool) -> io::Result<Option<(Api, String)>> {
    let port = if fixture {
        0
    } else {
        match fs::read_to_string(directory.join("api-port")) {
            Ok(value) if value.trim().eq_ignore_ascii_case("off") => return Ok(None),
            Ok(value) => value
                .trim()
                .parse::<std::num::NonZeroU16>()
                .map_err(|_| io::Error::other("api-port: 1–65535 / off"))?
                .get(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => paths::PORT,
            Err(error) => return Err(error),
        }
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .map_err(|error| io::Error::new(error.kind(), format!("127.0.0.1:{port}: {error}")))?;
    listener.set_nonblocking(true)?;
    let token = paths::token(&directory.join("api-token"))?;
    // Publish only a bound port. A crash releases the lock even if the file survives.
    let mut endpoint = tempfile::NamedTempFile::new_in(directory)?;
    writeln!(endpoint, "{}", listener.local_addr()?.port())?;
    endpoint.as_file().try_lock_shared()?;
    let endpoint = endpoint.persist(directory.join("api-endpoint"))?;
    Ok(Some((
        Api {
            listener,
            _endpoint: endpoint,
        },
        token,
    )))
}

type Server = JoinHandle<io::Result<()>>;

pub fn start(
    directory: &Path,
    idle_threshold: u64,
    fixture: bool,
) -> Result<(Shared, Server), Box<dyn Error>> {
    fs::create_dir_all(directory)?;
    // The optional TCP listener cannot enforce one recorder per history.
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join(".tracker.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            return Err("Another tracker is recording in this data folder.".into())
        }
        Err(fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    if let Err(error) = crate::backup::apply_pending_restore(directory, now_ms()) {
        eprintln!("{error}");
    }
    let storage = Storage::open(directory.join("activity.sqlite"))?;
    let preferences = crate::preferences::Preferences::load(&directory.join("settings.json"))?;
    let (api, token, warning) = match bind_api(directory, fixture) {
        Ok(Some((api, token))) => (Some(api), token, None),
        Ok(None) => (None, String::new(), None),
        Err(error) => {
            eprintln!(
                "Local API unavailable ({error}). Set api-port to 1–65535 or off and restart."
            );
            (None, String::new(), Some(error.to_string()))
        }
    };
    let mut shared = Shared::new(storage, token, idle_threshold);
    shared.recording_lock = Some(std::sync::Arc::new(lock));
    shared.api_error = warning;
    *shared.preferences.lock().unwrap() = preferences;
    shared.set_pause_file(directory.join("pause.json"));
    shared.begin_recording(now_ms())?;
    shared.restore_pause(now_ms())?;
    if !fixture {
        crate::backup::spawn_scheduler(shared.clone(), directory.to_owned());
    }
    let server = spawn_api(shared.clone(), api);
    Ok((shared, server))
}

pub fn serve(idle_threshold: u64) -> Result<(), Box<dyn Error>> {
    let (shared, server) = start(&paths::data_dir()?, idle_threshold, false)?;
    let computer = start_computer(&shared);
    let mut tracker = Tracker::new(shared.clone());
    let mut watcher = NativeWatcher::new();
    let mut last_retry = Instant::now();
    loop {
        if shared.control.lock().unwrap().shutdown {
            break;
        }
        if let Some(computer) = &computer {
            use draugr_time_watchers::ComputerWatcher;
            shared.control.lock().unwrap().status.computer_capabilities = computer.capabilities();
        }
        let start = Instant::now();
        if watcher.is_err() && last_retry.elapsed() >= Duration::from_secs(10) {
            watcher = NativeWatcher::new();
            last_retry = Instant::now();
        }
        let result = match &watcher {
            Ok(watcher) => tracker.poll_once(now_ms(), watcher, watcher),
            Err(error) => {
                let unavailable = Unavailable(error.clone());
                tracker.poll_once(now_ms(), &unavailable, &unavailable)
            }
        };
        if let Err(error) = result {
            let mut control = shared.control.lock().unwrap();
            control.status.state = "error".into();
            control.status.error = Some(error.to_string());
        }
        std::thread::sleep(Duration::from_secs(1).saturating_sub(start.elapsed()));
    }
    server.join().map_err(|_| "API server thread panicked")??;
    Ok(())
}

fn spawn_api(shared: Shared, api: Option<Api>) -> Server {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async move {
            let shutdown = shared.clone();
            let stop = async move {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {
                        if let Err(error) = shutdown.shutdown() {
                            eprintln!("Shutdown flush failed: {error}");
                        }
                    }
                    _ = shutdown.wait_for_shutdown() => {}
                }
            };
            let Some(api) = api else {
                stop.await;
                return Ok(());
            };
            let listener = tokio::net::TcpListener::from_std(api.listener)?;
            eprintln!("Draugr Time daemon listening on {}", listener.local_addr()?);
            let result = axum::serve(listener, crate::api::router(shared.clone()))
                .with_graceful_shutdown(stop)
                .await;
            if let Err(error) = shared.shutdown() {
                eprintln!("Shutdown flush failed: {error}");
            }
            result
        })
    })
}

/// Keep the returned native registration alive for the recording session.
pub fn start_computer(shared: &Shared) -> Option<draugr_time_watchers::NativeComputerWatcher> {
    use draugr_time_watchers::ComputerWatcher;
    let callback_shared = shared.clone();
    let callback = std::sync::Arc::new(move |event| {
        if let Err(error) = callback_shared.lifecycle(event) {
            let mut control = callback_shared.control.lock().unwrap();
            control.status.error = Some(format!("Computer lifecycle persistence failed: {error}"));
            control.status.state = "error".into();
        }
    });
    match draugr_time_watchers::NativeComputerWatcher::start(callback) {
        Ok(watcher) => {
            shared.control.lock().unwrap().status.computer_capabilities = watcher.capabilities();
            Some(watcher)
        }
        Err(error) => {
            shared.control.lock().unwrap().status.computer_capabilities=format!("Computer lifecycle unavailable: {error}; sleep/lock/off cannot be inferred from gaps");
            None
        }
    }
}
