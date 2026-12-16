//! Связь со службой: опрос состояния в фоне, команды, управление systemd.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use eframe::egui;
use shiftfix::config::Config;
use shiftfix::daemon;
use shiftfix::devices::{self, DeviceInfo};
use shiftfix::ipc::{self, Request, Status};
use shiftfix::service::{self, UNIT};
use shiftfix::sys::{lock, paths, proc};

use crate::toast::{Toast, ToastKind};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Service {
    /// Есть пользовательский systemd.
    pub systemd: bool,
    /// Юнит установлен (или файл автозапуска без systemd).
    pub installed: bool,
    pub autostart: bool,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    /// Ответ службы; окно берёт снимок каждый кадр, поэтому без копии.
    pub status: Option<Arc<Status>>,
    pub service: Service,
    /// Последние строки журнала службы, когда она не отвечает.
    pub journal: Vec<String>,
    /// Ошибка, после которой служба больше ничего не писала, — скорее всего,
    /// почему она остановилась.
    pub last_error: Option<String>,
    /// Устройства, которые окно нашло само, пока служба не отвечает
    /// (`None` — ещё не искало).
    pub local_devices: Option<Vec<DeviceInfo>>,
    /// Когда снимок обновлён: от него досчитывается простой устройств.
    pub updated: Option<Instant>,
}

#[derive(Clone, Copy, Debug)]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
    Autostart(bool),
    Install,
}

pub struct Link {
    shared: Arc<Mutex<Snapshot>>,
    toasts: Sender<Toast>,
    /// Разбудить поток опроса раньше срока; `true` — заодно спросить systemd.
    wake: Sender<bool>,
    /// Открыта страница «Устройства».
    devices_shown: Arc<AtomicBool>,
}

impl Link {
    /// `config` — файл окна: по нему роли устройств, найденных без службы.
    pub fn start(ctx: &egui::Context, toasts: Sender<Toast>, config: PathBuf) -> Link {
        let shared = Arc::new(Mutex::new(Snapshot::default()));
        let (wake, woken) = mpsc::channel();
        let devices_shown = Arc::new(AtomicBool::new(false));
        let link = Link {
            shared: shared.clone(),
            toasts,
            wake,
            devices_shown: devices_shown.clone(),
        };
        let ctx = ctx.clone();
        // Снимок пишет только этот поток: иначе ответ, полученный до команды,
        // мог лечь поверх полученного после, и переключатель откатывался.
        thread::Builder::new()
            .name("link".into())
            .spawn(move || {
                let mut round = 0u32;
                let mut with_service = true;
                loop {
                    // Без службы устройства ищем сами, но только для открытой
                    // страницы: незачем открывать все /dev/input/event* каждые 2 с.
                    let scan = with_service && devices_shown.load(Ordering::Relaxed);
                    refresh(&shared, with_service, scan.then_some(config.as_path()));
                    ctx.request_repaint();
                    round = round.wrapping_add(1);
                    // Раз в 400 мс, systemd — каждый пятый раз; команда будит раньше.
                    with_service = match woken.recv_timeout(Duration::from_millis(400)) {
                        Ok(service) => woken.try_iter().fold(service, |a, s| a || s),
                        Err(RecvTimeoutError::Timeout) => round.is_multiple_of(5),
                        Err(RecvTimeoutError::Disconnected) => return,
                    };
                }
            })
            .expect("поток связи со службой");
        link
    }

    pub fn snapshot(&self) -> Snapshot {
        self.shared.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Спросить службу и systemd сейчас, не дожидаясь очередного опроса.
    pub fn poll_now(&self) {
        let _ = self.wake.send(true);
    }

    /// Открыта ли страница «Устройства». Только что открыли — искать сразу.
    pub fn show_devices(&self, shown: bool) {
        let was = self.devices_shown.swap(shown, Ordering::Relaxed);
        if shown && !was {
            self.poll_now();
        }
    }

    /// Команда службе в фоне; по ошибке — всплывающее сообщение.
    pub fn send(&self, req: Request, success: Option<&'static str>) {
        let (toasts, wake) = (self.toasts.clone(), self.wake.clone());
        thread::spawn(move || {
            let toast = match ipc::request(&req) {
                Ok(_) => success.map(|text| Toast::new(ToastKind::Success, text)),
                Err(err) => Some(Toast::new(ToastKind::Error, format!("{err:#}"))),
            };
            if let Some(toast) = toast {
                let _ = toasts.send(toast);
            }
            let _ = wake.send(false);
        });
    }

    /// Действие со службой в фоне; итог — сообщением вместо «Выполняю…» с
    /// номером `id`.
    pub fn service(&self, action: ServiceAction, id: u64) {
        let (toasts, wake) = (self.toasts.clone(), self.wake.clone());
        thread::spawn(move || {
            let toast = match run_service_action(action) {
                Ok(text) => Toast::new(ToastKind::Success, text),
                Err(err) => Toast::new(ToastKind::Error, format!("{err:#}")),
            };
            let toast = toast.result_of(id);
            let _ = toasts.send(toast);
            let _ = wake.send(true);
        });
    }
}

/// Обновить снимок. `devices_config` — заодно поискать устройства, если
/// служба не отвечает.
fn refresh(shared: &Arc<Mutex<Snapshot>>, with_service: bool, devices_config: Option<&Path>) {
    let result = ipc::request(&Request::Status);
    let service = with_service.then(query_service);
    // journalctl и поиск устройств идут долго: под замком они держали бы кадр окна.
    let journal = (result.is_err() && with_service).then(journal);
    let local_devices = devices_config
        .filter(|_| result.is_err())
        .map(local_devices);
    let Ok(mut snap) = shared.lock() else { return };
    match result {
        Ok(response) => {
            snap.status = response.status.map(Arc::from);
            snap.journal.clear();
            snap.last_error = None;
            snap.local_devices = None;
        }
        Err(_) => {
            snap.status = None;
            if let Some((lines, last_error)) = journal {
                snap.journal = lines;
                snap.last_error = last_error;
            }
            if local_devices.is_some() {
                snap.local_devices = local_devices;
            }
        }
    }
    if let Some(service) = service {
        snap.service = service;
    }
    snap.updated = Some(Instant::now());
}

fn systemctl(args: &[&str]) -> Result<proc::Output> {
    let mut full = vec!["--user"];
    full.extend_from_slice(args);
    proc::run("systemctl", &full, Duration::from_secs(10))
}

fn query_service() -> Service {
    if paths::in_path("systemctl")
        && let Ok(out) = systemctl(&["show", UNIT, "--property=LoadState,UnitFileState"])
        && out.ok
    {
        let text = out.text();
        let value = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
                .unwrap_or_default()
                .to_owned()
        };
        return Service {
            systemd: true,
            installed: value("LoadState") == "loaded",
            autostart: value("UnitFileState") == "enabled",
        };
    }
    let autostart = autostart_file().exists();
    Service {
        systemd: false,
        installed: autostart,
        autostart,
    }
}

/// Последние строки журнала службы и ошибка, после которой служба больше
/// ничего не писала (`Snapshot::last_error`).
fn journal() -> (Vec<String>, Option<String>) {
    // В JSON у строки есть приоритет — ошибку видно не по тексту — и
    // SYSLOG_IDENTIFIER: по нему строки самого systemd отличаются от строк службы.
    let args = [
        "--user",
        "-u",
        UNIT,
        "-n",
        "60",
        "--no-pager",
        "-o",
        "json",
        "--output-fields=MESSAGE,PRIORITY,SYSLOG_IDENTIFIER",
    ];
    match proc::run("journalctl", &args, Duration::from_secs(4)) {
        Ok(out) => parse_journal(&out.text()),
        Err(_) => (Vec::new(), None),
    }
}

/// Разобрать `journalctl -o json`: по объекту на строку. Ошибка считается
/// причиной остановки, только если служба после неё больше ничего не писала:
/// если написала (при остановке — «выход»), остановилась она не из-за этой
/// ошибки. Многострочная ошибка (разбор TOML) приходит строками подряд, и
/// причина — первая из них: в ней сказано, что за ошибка и где.
fn parse_journal(json: &str) -> (Vec<String>, Option<String>) {
    let mut lines = Vec::new();
    let mut last_error = None;
    let mut in_error = false;
    for entry in json.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(entry) else {
            continue;
        };
        // Сообщение не в UTF-8 приходит массивом байтов — такие пропускаем.
        let Some(text) = entry["MESSAGE"].as_str() else {
            continue;
        };
        // Строки systemd о юните («Main process exited», «Stopped») пишутся
        // после строк службы и причину не меняют.
        if entry["SYSLOG_IDENTIFIER"].as_str() != Some("systemd") {
            // PRIORITY — строка с числом: 3 — err, меньше — ещё серьёзнее.
            let priority = entry["PRIORITY"]
                .as_str()
                .and_then(|p| p.parse::<u8>().ok());
            let error = priority.is_some_and(|p| p <= 3);
            if !error {
                last_error = None;
            } else if !in_error {
                last_error = Some(text.to_owned());
            }
            in_error = error;
        }
        lines.push(text.to_owned());
    }
    (lines, last_error)
}

/// Устройства так, как их увидит служба с конфигом `config`.
fn local_devices(config: &Path) -> Vec<DeviceInfo> {
    let cfg = Config::load(config).unwrap_or_default();
    devices::event_nodes()
        .iter()
        .filter_map(|p| devices::describe(p, &cfg))
        .collect()
}

fn autostart_file() -> PathBuf {
    paths::config_home()
        .join("autostart")
        .join("shiftfix.desktop")
}

fn daemon_binary() -> PathBuf {
    let path = paths::sibling_binary("shiftfix");
    fs::canonicalize(&path).unwrap_or(path)
}

fn unit_text() -> String {
    service::unit_text(&daemon_binary(), service::graphical_target_active())
}

/// Действие со службой: через systemd или без него. Его же выполняет
/// `--background` (запуск из меню приложений).
pub fn run_service_action(action: ServiceAction) -> Result<String> {
    let systemd =
        paths::in_path("systemctl") && systemctl(&["show-environment"]).is_ok_and(|o| o.ok);
    if !systemd {
        return run_without_systemd(action);
    }
    match action {
        ServiceAction::Start => {
            systemctl(&["start", UNIT])?.check("запуск")?;
            wait_for_systemd_service()?;
            Ok("Служба запущена".into())
        }
        ServiceAction::Stop => systemctl(&["stop", UNIT])?
            .check("остановка")
            .map(|()| "Служба остановлена".into()),
        ServiceAction::Restart => {
            systemctl(&["restart", UNIT])?.check("перезапуск")?;
            wait_for_systemd_service()?;
            Ok("Служба перезапущена".into())
        }
        ServiceAction::Autostart(true) => systemctl(&["enable", UNIT])?
            .check("автозапуск")
            .map(|()| "Автозапуск включён".into()),
        ServiceAction::Autostart(false) => systemctl(&["disable", UNIT])?
            .check("автозапуск")
            .map(|()| "Автозапуск выключен".into()),
        ServiceAction::Install => {
            let path = paths::config_home().join("systemd/user").join(UNIT);
            fs::create_dir_all(path.parent().expect("parent")).context("каталог юнитов systemd")?;
            fs::write(&path, unit_text())
                .with_context(|| format!("не записывается {}", path.display()))?;
            systemctl(&["daemon-reload"])?.check("daemon-reload")?;
            systemctl(&["enable", "--now", UNIT])?.check("включение службы")?;
            wait_for_systemd_service()?;
            Ok("Служба установлена и запущена".into())
        }
    }
}

fn run_without_systemd(action: ServiceAction) -> Result<String> {
    match action {
        ServiceAction::Start | ServiceAction::Restart => {
            if matches!(action, ServiceAction::Restart) {
                let _ = ipc::request(&Request::Quit);
                // Пока прежняя служба держит блокировку, новая сразу выйдет
                // с «уже запущен».
                wait_for_unlock(&daemon::lock_path(), STOP_WAIT)?;
            }
            start_direct()?;
            Ok(if matches!(action, ServiceAction::Restart) {
                "Служба перезапущена".into()
            } else {
                "Служба запущена".into()
            })
        }
        ServiceAction::Stop => {
            ipc::request(&Request::Quit)?;
            wait_for_unlock(&daemon::lock_path(), STOP_WAIT)?;
            Ok("Служба остановлена".into())
        }
        ServiceAction::Autostart(true) | ServiceAction::Install => {
            let path = autostart_file();
            fs::create_dir_all(path.parent().expect("parent"))?;
            // Тот же текст, что пишет install.sh (`shiftfix --print-autostart`).
            fs::write(&path, service::autostart_text(&daemon_binary()))?;
            if matches!(action, ServiceAction::Install) {
                start_direct().context("автозапуск включён, но запуск службы не подтверждён")?;
                return Ok("Автозапуск включён, служба запущена".into());
            }
            Ok("Автозапуск включён".into())
        }
        ServiceAction::Autostart(false) => {
            remove_autostart(&autostart_file())?;
            Ok("Автозапуск выключен".into())
        }
    }
}

fn remove_autostart(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("не удалось удалить {}", path.display())),
    }
}

/// Служба ищет устройства и может ждать повторной проверки прав доступа.
const START_WAIT: Duration = Duration::from_secs(5);
const STOP_WAIT: Duration = Duration::from_secs(5);
const STATUS_WAIT: Duration = Duration::from_millis(300);

fn status_pid() -> Option<u32> {
    let response = ipc::request_with_timeout(&Request::Status, STATUS_WAIT).ok()?;
    Some(response.status?.pid).filter(|pid| *pid != 0)
}

fn start_direct() -> Result<()> {
    if status_pid().is_some() {
        return Ok(());
    }
    let mut child = proc::spawn_background(daemon_binary(), &[])?;
    let result = wait_for_child(&mut child, START_WAIT, status_pid);
    // Даже если ответ запоздал, оставляем службу работать и не оставляем зомби.
    thread::spawn(move || child.wait());
    result
}

fn wait_for_child(
    child: &mut Child,
    timeout: Duration,
    mut status: impl FnMut() -> Option<u32>,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(exit) = child.try_wait()? {
            bail!("служба завершилась при запуске ({exit})");
        }
        let ready = status() == Some(child.id());
        if let Some(exit) = child.try_wait()? {
            bail!("служба завершилась при запуске ({exit})");
        }
        if ready {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("служба не подтвердила запуск за {} мс", timeout.as_millis());
        }
        thread::sleep(
            Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn wait_for_systemd_service() -> Result<()> {
    // Type=simple может успешно отчитаться ещё до завершения инициализации.
    // Ответ должен прийти именно от MainPID юнита, а не от другой копии.
    let deadline = Instant::now() + START_WAIT;
    loop {
        let out = systemctl(&["show", UNIT, "--property=MainPID", "--value"])?;
        out.check("проверка службы")?;
        let pid = out
            .text()
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|pid| *pid != 0);
        if pid.is_some() && status_pid() == pid {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "служба systemd не подтвердила запуск за {} с",
                START_WAIT.as_secs()
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Ждать, пока блокировку `path` отпустят.
fn wait_for_unlock(path: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    // Взятая блокировка тут же отпускается: файл закрывается в конце выражения.
    while lock::try_lock(path)?.is_none() {
        if Instant::now() >= deadline {
            bail!("прежняя служба не остановилась за {} с", timeout.as_secs());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Проверка системы (`shiftfix --check`) в фоне.
#[derive(Clone, Default)]
pub struct Check(Arc<Mutex<CheckState>>);

#[derive(Default)]
enum CheckState {
    #[default]
    NotRun,
    Running,
    Done(String),
}

impl Check {
    pub fn start(&self, ctx: &egui::Context) {
        self.set(CheckState::Running);
        let (check, ctx) = (self.clone(), ctx.clone());
        thread::spawn(move || {
            let text = match proc::run(
                &daemon_binary().to_string_lossy(),
                &["--check"],
                Duration::from_secs(20),
            ) {
                Ok(o) => {
                    let mut text = o.text();
                    if !o.stderr.is_empty() {
                        text.push_str(&o.stderr);
                    }
                    text
                }
                Err(err) => format!("Не удалось запустить проверку: {err:#}"),
            };
            check.set(CheckState::Done(text));
            ctx.request_repaint();
        });
    }

    pub fn running(&self) -> bool {
        self.0
            .lock()
            .is_ok_and(|s| matches!(*s, CheckState::Running))
    }

    /// Вывод последней проверки; `None` — ещё не запускали или она идёт.
    pub fn output(&self) -> Option<String> {
        match &*self.0.lock().ok()? {
            CheckState::Done(text) => Some(text.clone()),
            _ => None,
        }
    }

    fn set(&self, state: CheckState) {
        if let Ok(mut s) = self.0.lock() {
            *s = state;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_reports_a_real_early_exit_instead_of_success() {
        let mut child = proc::spawn_background("sh", &["-c", "exit 78"]).unwrap();
        let err = wait_for_child(&mut child, Duration::from_secs(2), || None).unwrap_err();
        assert!(err.to_string().contains("78"), "{err:#}");
        // No child is left behind once try_wait reaped it.
        assert_eq!(child.try_wait().unwrap().unwrap().code(), Some(78));
    }

    #[test]
    fn another_process_cannot_confirm_start_but_the_new_daemon_can() {
        let mut child = proc::spawn_background("sleep", &["5"]).unwrap();
        let pid = child.id();
        let stale = wait_for_child(&mut child, Duration::ZERO, || Some(pid.wrapping_add(1)));
        let mut polls = 0;
        let ready = wait_for_child(&mut child, Duration::from_secs(1), || {
            polls += 1;
            (polls >= 2).then_some(pid)
        });
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            stale
                .unwrap_err()
                .to_string()
                .contains("не подтвердила запуск")
        );
        assert!(ready.is_ok(), "{ready:?}");
        assert!(polls >= 2);
    }

    #[test]
    fn disabling_autostart_checks_real_file_removal_errors() {
        let dir = crate::testutil::TempDir::new("autostart-remove");
        let entry = dir.join("shiftfix.desktop");
        assert!(remove_autostart(&entry).is_ok());
        fs::create_dir(&entry).unwrap();
        let err = remove_autostart(&entry).unwrap_err();
        assert!(entry.exists());
        assert!(err.to_string().contains("shiftfix.desktop"), "{err:#}");
        fs::remove_dir(&entry).unwrap();
        fs::write(&entry, "[Desktop Entry]").unwrap();
        remove_autostart(&entry).unwrap();
        assert!(!entry.exists());
    }

    #[test]
    fn journal_error_is_found_by_priority() {
        let json = r#"{"MESSAGE":"готов: раскладки us, ru","PRIORITY":"6","SYSLOG_IDENTIFIER":"shiftfix"}
{"MESSAGE":"нет доступа к 3 устройствам в /dev/input","PRIORITY":"3","SYSLOG_IDENTIFIER":"shiftfix"}
{"MESSAGE":"shiftfix.service: Main process exited, code=exited, status=2/INVALIDARGUMENT","PRIORITY":"5","SYSLOG_IDENTIFIER":"systemd"}
{"MESSAGE":[208,189,208],"PRIORITY":"3"}
не JSON
"#;
        let (lines, last_error) = parse_journal(json);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "готов: раскладки us, ru");
        assert_eq!(
            last_error.as_deref(),
            Some("нет доступа к 3 устройствам в /dev/input")
        );
        assert_eq!(
            parse_journal(r#"{"MESSAGE":"выход","PRIORITY":"6"}"#).1,
            None
        );
    }

    #[test]
    fn error_before_normal_exit_is_not_the_cause() {
        // Ошибка во время работы, потом службу остановили: она написала «выход».
        let json = r#"{"MESSAGE":"конфиг не перечитан: неверное значение","PRIORITY":"3","SYSLOG_IDENTIFIER":"shiftfix"}
{"MESSAGE":"выход","PRIORITY":"6","SYSLOG_IDENTIFIER":"shiftfix"}
{"MESSAGE":"Stopped shiftfix.service - shiftfix.","PRIORITY":"6","SYSLOG_IDENTIFIER":"systemd"}
"#;
        assert_eq!(parse_journal(json).1, None);
    }

    #[test]
    fn multiline_error_is_the_cause_by_its_first_line() {
        // Ошибка разбора TOML при запуске: в журнале — по записи на строку.
        let json = r#"{"MESSAGE":"config: /home/u/.config/shiftfix/config.toml: неверное значение: TOML parse error at line 1, column 16","PRIORITY":"3","SYSLOG_IDENTIFIER":"shiftfix"}
{"MESSAGE":"  |","PRIORITY":"3","SYSLOG_IDENTIFIER":"shiftfix"}
{"MESSAGE":"1 | key_delay_ms = \"x\"","PRIORITY":"3","SYSLOG_IDENTIFIER":"shiftfix"}
{"MESSAGE":"  |                ^^^","PRIORITY":"3","SYSLOG_IDENTIFIER":"shiftfix"}
{"MESSAGE":"invalid type: string \"x\", expected u64","PRIORITY":"3","SYSLOG_IDENTIFIER":"shiftfix"}
{"MESSAGE":"shiftfix.service: Main process exited, code=exited, status=2/INVALIDARGUMENT","PRIORITY":"5","SYSLOG_IDENTIFIER":"systemd"}
"#;
        assert_eq!(
            parse_journal(json).1.as_deref(),
            Some(
                "config: /home/u/.config/shiftfix/config.toml: неверное значение: TOML parse error at line 1, column 16"
            )
        );
    }

    #[test]
    fn restart_waits_for_old_service_lock() {
        let path =
            std::env::temp_dir().join(format!("shiftfix-gui-test-{}.lock", std::process::id()));
        let held = lock::try_lock(&path).unwrap().expect("блокировка свободна");
        assert!(wait_for_unlock(&path, Duration::from_millis(100)).is_err());

        let start = Instant::now();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            drop(held);
        });
        wait_for_unlock(&path, Duration::from_secs(5)).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(200));
        release.join().unwrap();
        let _ = fs::remove_file(&path);
    }
}
