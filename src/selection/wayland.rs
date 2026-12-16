//! Wayland с протоколом data-control (KDE, Hyprland, Sway…): выделение
//! читается и вставляется через wl-clipboard.

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::Event;
use super::clipboard::{Clipboard, Paste, TEXT_TYPES, UTF8};
use crate::config::Config;
use crate::engine::{Keys, Selection};
use crate::sys::proc::{TIMEOUT, feed, run, session_command};

pub(crate) struct WlClipboard {
    paste: Paste,
    wl_paste: String,
    wl_copy: String,
}

impl WlClipboard {
    pub fn new(cfg: &Config, wl_paste: &str, wl_copy: &str) -> Self {
        WlClipboard {
            paste: Paste::new(cfg),
            wl_paste: wl_paste.into(),
            wl_copy: wl_copy.into(),
        }
    }

    fn list_types(&self, primary: bool) -> Option<Vec<String>> {
        let base: &[&str] = if primary { &["--primary"] } else { &[] };
        let list = run(
            &self.wl_paste,
            &[base, &["--list-types"][..]].concat(),
            Duration::from_secs(1),
        )
        .ok()?;
        if !list.ok {
            return (list.stderr == "Nothing is copied").then(Vec::new);
        }
        Some(
            String::from_utf8_lossy(&list.stdout)
                .lines()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(String::from)
                .collect(),
        )
    }

    fn read_from(&self, primary: bool, mime: &str) -> Option<Vec<u8>> {
        let base: &[&str] = if primary { &["--primary"] } else { &[] };
        let out = run(
            &self.wl_paste,
            &[base, &["--no-newline", "--type", mime][..]].concat(),
            TIMEOUT,
        )
        .ok()?;
        out.ok.then_some(out.stdout)
    }
}

impl Clipboard for WlClipboard {
    const TEXT: &str = UTF8;
    const PLAIN_ALIASES: bool = true;

    fn types(&self) -> Option<Vec<String>> {
        self.list_types(false)
    }

    fn read(&self, mime: &str) -> Option<Vec<u8>> {
        self.read_from(false, mime)
    }

    fn copy(&self, data: &[u8], mime: &str) -> Result<()> {
        feed(&self.wl_copy, &["--type", mime], data)
    }

    fn clear(&self) -> Result<()> {
        run(&self.wl_copy, &["--clear"], TIMEOUT)?.check("не удалось очистить буфер обмена")
    }
}

impl Selection for WlClipboard {
    fn read_primary(&mut self) -> Option<String> {
        let types = self.list_types(true)?;
        let mime = TEXT_TYPES
            .iter()
            .find_map(|m| types.iter().find(|t| t.eq_ignore_ascii_case(m)))?;
        self.read_from(true, mime)
            .map(|data| String::from_utf8_lossy(&data).into_owned())
    }

    fn paste(&mut self, text: &str, keys: &mut dyn Keys) -> Result<()> {
        self.paste.run(self, text, keys)
    }
}

/// `wl-paste --primary --watch` печатает размер каждого нового выделения.
/// `Ok(())` — служба завершается или слежение остановлено (`stop`), ошибка —
/// почему wl-paste завершился сам.
pub fn watch(send: &dyn Fn(Event) -> bool, stop: &AtomicBool, wl_paste: &str) -> Result<()> {
    let started = Instant::now();
    let mut cmd = session_command(wl_paste);
    cmd.args(["--primary", "--watch", "sh", "-c", "wc -c"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: в pre_exec только async-signal-safe prctl: wl-paste завершится вместе со службой.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong);
            Ok(())
        });
    }
    let mut child = cmd.spawn().context("wl-paste")?;
    let mut stderr = child.stderr.take().expect("stderr");
    let errors = thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let stdout = BufReader::new(child.stdout.take().expect("stdout"));
    // Стоп или получателя больше нет: остановить wl-paste и не оставить зомби.
    let mut quit = || -> Result<()> {
        let _ = child.kill();
        let _ = child.wait();
        Ok(())
    };
    let mut announced = false;
    for line in stdout.lines() {
        let Ok(line) = line else { break };
        if stop.load(Ordering::Relaxed) {
            return quit();
        }
        if !announced {
            announced = true;
            if !send(Event::Watch(Ok("wl-clipboard"))) {
                return quit();
            }
        }
        if started.elapsed() < Duration::from_millis(700) {
            continue; // первое событие — уже существующее выделение
        }
        if let Ok(size) = line.trim().parse()
            && !send(Event::Primary(size))
        {
            return quit();
        }
    }
    let _ = child.wait();
    let err = errors.join().unwrap_or_default();
    if err.trim().is_empty() {
        bail!("wl-paste завершился");
    }
    bail!("wl-paste: {}", err.trim())
}

#[cfg(test)]
pub(super) mod tests {
    use std::fs;
    use std::path::Path;

    use super::super::clipboard::testing::App;
    use super::*;
    use crate::testutil::{TempDir, write_script};

    /// Фальшивые wl-paste/wl-copy: буферы — файлы `clip`/`primary` и их типы.
    fn fake_tools(dir: &Path) -> (String, String) {
        let paste = r#"d="$(dirname "$0")"; sel=clip
[ "$1" = "--primary" ] && { sel=primary; shift; }
[ -f "$d/$sel" ] || { echo "Nothing is copied" >&2; exit 1; }
if [ "$1" = "--list-types" ]; then cat "$d/$sel.types"; exit 0; fi
[ "$1" = "--no-newline" ] && [ "$2" = "--type" ] || exit 2
grep -Fqx -- "$3" "$d/$sel.types" || { echo "no type $3" >&2; exit 1; }
if [ "$3" = STRING ] && [ -f "$d/other-string" ]; then cat "$d/other-string"; exit 0; fi
cat "$d/$sel""#;
        let copy = r#"d="$(dirname "$0")"
if [ "$1" = "--clear" ]; then rm -f "$d/clip" "$d/clip.types"; exit 0; fi
[ "$1" = "--type" ] || exit 2
[ "$2" = image/bmp ] && { echo "не удалось" >&2; exit 1; }
cat > "$d/clip"
if [ "$2" = text/plain\;charset=utf-8 ] && [ -f "$d/plain-aliases" ]; then
    printf '%s\n' text/plain 'text/plain;charset=utf-8' TEXT STRING UTF8_STRING > "$d/clip.types"
else printf '%s\n' "$2" > "$d/clip.types"
fi"#;
        (
            write_script(dir, "wl-paste", paste),
            write_script(dir, "wl-copy", copy),
        )
    }

    pub(in crate::selection) fn clipboard(dir: &Path) -> WlClipboard {
        let (paste, copy) = fake_tools(dir);
        let cfg = Config {
            paste_restore: Duration::ZERO,
            ..Config::default()
        };
        WlClipboard::new(&cfg, &paste, &copy)
    }

    #[test]
    fn reads_primary_text_only() {
        let dir = TempDir::new("clip-primary");
        let mut clip = clipboard(&dir);
        assert_eq!(clip.read_primary(), None);
        fs::write(dir.join("primary"), "Ghbdtn").unwrap();
        fs::write(
            dir.join("primary.types"),
            "TEXT\ntext/plain;charset=utf-8\n",
        )
        .unwrap();
        assert_eq!(clip.read_primary().as_deref(), Some("Ghbdtn"));
        fs::write(dir.join("primary.types"), "image/png\n").unwrap();
        assert_eq!(clip.read_primary(), None);
    }

    #[test]
    fn distinguishes_empty_clipboard_from_command_failure() {
        let dir = TempDir::new("clip-types");
        assert_eq!(clipboard(&dir).types(), Some(vec![]));

        let failed_paste = write_script(&dir, "failed", "echo 'Failed to connect' >&2; exit 1");
        let clip = WlClipboard::new(&Config::default(), &failed_paste, "wl-copy");
        assert_eq!(clip.types(), None);
    }

    #[test]
    fn pastes_and_restores_previous_clipboard() {
        let dir = TempDir::new("clip-paste");
        let mut clip = clipboard(&dir);
        fs::write(dir.join("clip"), [0x89, b'P', b'N', b'G']).unwrap();
        fs::write(dir.join("clip.types"), "image/png\n").unwrap();
        let mut app = App::new(&dir);
        clip.paste("Привет мир", &mut app).unwrap();
        assert_eq!(app.pasted, ["Привет мир"]);
        assert_eq!(
            fs::read(dir.join("clip")).unwrap(),
            [0x89, b'P', b'N', b'G']
        );
        assert_eq!(
            fs::read_to_string(dir.join("clip.types")).unwrap(),
            "image/png\n"
        );

        // Пустой буфер обмена после вставки снова пуст.
        fs::remove_file(dir.join("clip")).unwrap();
        clip.paste("ещё", &mut app).unwrap();
        assert_eq!(app.pasted.last().unwrap(), "ещё");
        assert!(!dir.join("clip").exists());

        // Пароль из менеджера паролей не читаем и не заменяем.
        fs::write(dir.join("clip"), "s3cret").unwrap();
        fs::write(
            dir.join("clip.types"),
            "text/plain;charset=utf-8\nx-kde-passwordManagerHint\n",
        )
        .unwrap();
        assert!(clip.paste("и ещё", &mut app).is_err());
        assert_eq!(app.pasted, ["Привет мир", "ещё"]);
        assert_eq!(fs::read_to_string(dir.join("clip")).unwrap(), "s3cret");
    }

    #[test]
    fn restores_every_supported_plain_alias_but_not_differing_payloads() {
        let dir = TempDir::new("clip-aliases");
        let mut clip = clipboard(&dir);
        let aliases = "text/plain\ntext/plain;charset=utf-8\nTEXT\nSTRING\nUTF8_STRING\n";
        fs::write(dir.join("plain-aliases"), "").unwrap();
        fs::write(dir.join("clip"), "original").unwrap();
        fs::write(dir.join("clip.types"), aliases).unwrap();
        let mut app = App::new(&dir);
        clip.paste("Привет", &mut app).unwrap();
        assert_eq!(app.pasted, ["Привет"]);
        assert_eq!(fs::read_to_string(dir.join("clip.types")).unwrap(), aliases);
        for mime in aliases.lines() {
            assert_eq!(
                clip.read(mime).as_deref(),
                Some(b"original".as_slice()),
                "{mime}"
            );
        }
        fs::write(dir.join("other-string"), "different bytes").unwrap();
        assert!(clip.paste("more", &mut app).is_err());
        assert_eq!(app.pasted, ["Привет"]);
        assert_eq!(
            clip.read("STRING").as_deref(),
            Some(b"different bytes".as_slice())
        );
        assert_eq!(clip.read(UTF8).as_deref(), Some(b"original".as_slice()));
    }

    #[test]
    fn restores_clipboard_when_paste_fails() {
        let dir = TempDir::new("clip-paste-fails");
        let mut clip = clipboard(&dir);
        fs::write(dir.join("clip"), "было").unwrap();
        fs::write(dir.join("clip.types"), format!("{UTF8}\n")).unwrap();
        let mut app = App::new(&dir);
        app.broken = true;
        assert!(clip.paste("стало", &mut app).is_err());
        assert_eq!(fs::read_to_string(dir.join("clip")).unwrap(), "было");
    }

    #[test]
    fn failed_restore_does_not_fail_paste() {
        // Текст уже вставлен: если прежний буфер не вернуть, движок всё равно
        // должен переключить раскладку и запомнить исправление.
        let dir = TempDir::new("clip-restore-fails");
        let mut clip = clipboard(&dir);
        fs::write(dir.join("clip"), "BM").unwrap();
        fs::write(dir.join("clip.types"), "image/bmp\n").unwrap();
        let mut app = App::new(&dir);
        clip.paste("Привет", &mut app).unwrap();
        assert_eq!(app.pasted, ["Привет"]);
    }

    #[test]
    fn watch_stops_on_request() {
        let dir = TempDir::new("clip-watch");
        let wl_paste = write_script(&dir, "wl-paste", "while :; do echo 3; sleep 0.05; done");
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let (done_tx, done) = std::sync::mpsc::channel();
        let flag = std::sync::Arc::clone(&stop);
        thread::spawn(move || done_tx.send(watch(&|e| tx.send(e).is_ok(), &flag, &wl_paste)));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(Event::Watch(Ok("wl-clipboard")))
        ));
        stop.store(true, Ordering::Relaxed);
        assert!(matches!(
            done.recv_timeout(Duration::from_secs(5)),
            Ok(Ok(()))
        ));
    }

    #[test]
    fn watch_stops_wl_paste_when_receiver_is_gone() {
        let dir = TempDir::new("clip-watch-gone");
        let wl_paste = write_script(
            &dir,
            "wl-paste",
            r#"echo $$ > "$(dirname "$0")/pid"; while :; do echo 3; sleep 0.05; done"#,
        );
        assert!(watch(&|_| false, &AtomicBool::new(false), &wl_paste).is_ok());
        let pid = fs::read_to_string(dir.join("pid")).unwrap();
        let proc = format!("/proc/{}", pid.trim());
        assert!(!Path::new(&proc).exists(), "wl-paste не дождались: {proc}");
    }

    #[test]
    fn watch_says_why_wl_paste_exited() {
        let dir = TempDir::new("clip-watch-exit");
        let error = |wl_paste: &str| {
            let result = watch(&|_| true, &AtomicBool::new(false), wl_paste);
            format!("{:#}", result.unwrap_err())
        };
        let noisy = write_script(&dir, "noisy", "echo boom >&2; exit 1");
        assert_eq!(error(&noisy), "wl-paste: boom");
        let quiet = write_script(&dir, "quiet", "exit 1");
        assert_eq!(error(&quiet), "wl-paste завершился");
        let missing = dir.join("missing");
        assert!(error(&missing.to_string_lossy()).starts_with("wl-paste: "));
    }
}
