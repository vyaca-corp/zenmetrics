//! ZenMetrics — cross-platform core (Tauri v2).
//!
//! Milestones 1–2 and the first-run setup (6) of docs/CROSS_PLATFORM_PLAN.md:
//! the app shell, settings store, activity timeline, statistics and setup. TeamLogger control (DevTools),
//! the scheduler loop, tray, notifications and phone come next.

mod activity;
mod cdp;
mod commands;
mod control;
mod history;
mod insights;
mod launch;
mod phone;
mod runtime;
mod sound;
mod schedule;
mod store;
mod teamlogger;
mod tray;

use std::sync::Mutex;
use tauri::Manager;

pub struct AppState {
    pub paths: store::Paths,
    pub cfg: Mutex<store::Config>,
    pub log: activity::ActivityLog,
    pub sched: Mutex<schedule::Scheduler>,
    pub log_lines: Mutex<Vec<String>>,
    /// Set once the web UI has made its first call.
    pub ui_seen: std::sync::atomic::AtomicBool,
    /// What TeamLogger is doing (updated by the poller every few seconds).
    pub live: Mutex<control::Live>,
    /// Phone alerts (ntfy); set up once the app runs.
    pub phone: std::sync::OnceLock<phone::Phone>,
    /// A TeamLogger click is in progress: the schedule waits.
    pub busy: std::sync::atomic::AtomicBool,
    /// What happened to each planned break, by day.
    pub history: history::History,
    /// "Connect" is restarting TeamLogger: don't warn that it's disconnected meanwhile.
    pub connecting: std::sync::atomic::AtomicBool,
}

impl AppState {
    pub fn new(paths: store::Paths) -> Self {
        let cfg = store::load_config(&paths.config_file);
        let history = history::History::new(paths.data_dir.clone());
        let mut sched = schedule::Scheduler::new(false);
        // today's skips and taken breaks survive a restart
        let today = chrono::Local::now().date_naive();
        history::restore_into(&mut sched, today, &history.day(today));
        if cfg.autostart {
            sched.set_running(&cfg, true, chrono::Local::now().naive_local());
        }
        let log = activity::ActivityLog::new(paths.data_dir.clone());
        history::reconcile_with_timeline(&mut sched, &cfg, &log, today);
        let state = AppState {
            log,
            cfg: Mutex::new(cfg),
            sched: Mutex::new(sched),
            log_lines: Mutex::new(Vec::new()),
            ui_seen: Default::default(),
            live: Mutex::new(control::Live::default()),
            phone: std::sync::OnceLock::new(),
            busy: Default::default(),
            history,
            connecting: Default::default(),
            paths,
        };
        state.add_log(format!("Settings: {}", state.paths.config_file.display()));
        state.add_log(format!("Timeline: {}", state.paths.data_dir.display()));
        state
    }

    pub fn add_log(&self, msg: impl AsRef<str>) {
        let line = format!("{}  {}", chrono::Local::now().format("%H:%M:%S"), msg.as_ref());
        self.append_log_file(&line);
        #[cfg(debug_assertions)]
        eprintln!("{line}");
        let mut lines = self.log_lines.lock().unwrap();
        lines.push(line);
        let excess = lines.len().saturating_sub(500);
        lines.drain(..excess);
    }
}

impl AppState {
    /// Keep the activity log on disk too (`zenmetrics.log`, about 1 MB at most, one
    /// older file kept), so what happened can be looked at after the fact.
    fn append_log_file(&self, line: &str) {
        use std::io::Write;
        let path = self.paths.data_dir.join("zenmetrics.log");
        if std::fs::metadata(&path).map(|m| m.len() > 1_000_000).unwrap_or(false) {
            let _ = std::fs::rename(&path, self.paths.data_dir.join("zenmetrics.log.1"));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{}  {line}", chrono::Local::now().format("%Y-%m-%d"));
        }
    }
}

/// TeamLogger's connection changed (or was found missing at start): tell the
/// window, and when it's lost, bring the window up and send a notification so
/// it can't go unnoticed (breaks can't be taken or ended without it).
fn connection_changed(app: &tauri::AppHandle, connected: bool) {
    use tauri::Emitter;
    use tauri_plugin_notification::NotificationExt;
    let _ = app.emit("teamlogger-connection", connected);
    if connected {
        return;
    }
    let state = app.state::<AppState>();
    if !state.cfg.lock().unwrap().onboarded {
        return; // the first-run setup covers connecting
    }
    state.add_log("TeamLogger isn't connected — showing the window and a notification");
    let _ = app
        .notification()
        .builder()
        .title("TeamLogger isn't connected")
        .body("ZenMetrics can't take or end your breaks until it's connected. Open ZenMetrics and press Connect.")
        .show();
    tray::show_main(app);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let state = AppState::new(store::Paths::resolve());
    tauri::Builder::default()
        // a second launch just shows the running window
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| tray::show_main(app)))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, None))
        .manage(state)
        // the countdown in the menu bar / top bar / tray
        .setup(|app| {
            let handle = app.handle().clone();
            let state = app.state::<AppState>();
            let log_handle = handle.clone();
            let _ = state.phone.set(phone::Phone::new(move |m| log_handle.state::<AppState>().add_log(m)));
            runtime::restore(&state);
            tray::setup(app.handle())?;
            start_poller(handle.clone());
            runtime::start(handle.clone());
            runtime::start_phone_listener(&handle);
            Ok(())
        })
        // closing the window keeps the app (and the schedule) running, like the Linux app
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" && !tray::QUITTING.load(std::sync::atomic::Ordering::SeqCst) {
                    api.prevent_close();
                    let _ = window.hide();
                    hint_still_running(window.app_handle());
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::update_config,
            commands::add_break,
            commands::remove_break,
            commands::new_phone_topic,
            commands::status,
            commands::set_running,
            commands::skip_today,
            commands::skip_next,
            commands::insights,
            commands::questions,
            commands::ask,
            commands::dismiss_tip,
            commands::unskip_today,
            commands::dashboard,
            commands::period,
            commands::day_detail,
            commands::activity_log,
            commands::not_yet,
            commands::teamlogger_status,
            commands::connect_teamlogger,
            commands::break_now,
            commands::resume_now,
            commands::extend_break,
            commands::phone_test,
            commands::set_teamlogger_path,
            commands::set_breaks,
            commands::suggested_breaks,
            commands::phone_qr,
        ])
        .build(tauri::generate_context!())
        .expect("error while starting ZenMetrics")
        .run(|_app, _event| {
            // macOS: clicking the Dock icon brings the hidden window back
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _event {
                tray::show_main(_app);
            }
        });
}

/// Every 5 s: read TeamLogger (read-only), record the timeline, and keep
/// TeamLogger's own daily total. Never clicks anything.
fn start_poller(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let mut tick: u64 = 0;
        let mut was_connected = None;
        loop {
            let state = app.state::<AppState>();
            let port = state.cfg.lock().unwrap().port;
            let live = if teamlogger::control_port_open(port) {
                control::read_live(port)
            } else {
                control::Live::default()
            };
            let now = chrono::Local::now();
            let sample = match live.state {
                "working" | "meeting" => Some("active"),
                "break" => Some("break"),
                _ => None,
            };
            if let Some(s) = sample {
                let _ = state.log.record(s, now.timestamp() as f64);
            }
            if tick % 3 == 0 {
                if let Some(total) = live.total {
                    let _ = state.log.set_tl_total(now.date_naive(), total);
                }
            }
            // while "Connect" restarts TeamLogger the port is briefly closed: that's not a loss
            let connecting = state.connecting.load(std::sync::atomic::Ordering::SeqCst);
            if was_connected != Some(live.connected) && !(connecting && !live.connected) {
                was_connected = Some(live.connected);
                state.add_log(if live.connected { "TeamLogger connected" } else { "TeamLogger not connected" });
                connection_changed(&app, live.connected);
            }
            *state.live.lock().unwrap() = live;
            tick += 1;
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    });
}

/// The first time the window is closed, say where the app went (once per run).
fn hint_still_running(app: &tauri::AppHandle) {
    use tauri_plugin_notification::NotificationExt;
    static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SHOWN.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let place = if cfg!(target_os = "macos") { "menu bar" } else if cfg!(target_os = "windows") { "system tray" } else { "top bar" };
    let _ = app
        .notification()
        .builder()
        .title("ZenMetrics is still running")
        .body(format!("Your breaks keep running. Open it again from the {place}."))
        .show();
}
