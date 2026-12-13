//! Общее для тестов окна: копии помощников из `testutil` библиотеки с теми же
//! именами (её тестовый код, `cfg(test)`, окну недоступен) и своя шина DBus.

use std::env;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Пустой временный каталог `shiftfix-<tag>-<pid>-<n>`, свой у каждого вызова:
/// тесты идут параллельно. Удаляется в Drop, в том числе при панике. В нём
/// бывают Unix-сокеты, а их путь — не длиннее 107 байт: при длинном TMPDIR
/// каталог создаётся в /tmp.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let base = Some(env::temp_dir())
            .filter(|t| t.as_os_str().len() <= 60)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let dir = base.join(format!("shiftfix-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir); // остаток прогона с тем же pid
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Исполняемый скрипт `dir/name`: `#!/bin/sh` и `body`. Возвращает путь к нему.
///
/// Файл пишет отдельный `sh`, а не этот процесс: иначе соседний тест,
/// запуская процесс, унаследовал бы открытый на запись файл, и запуск скрипта
/// упал бы с ETXTBSY.
pub fn write_script(dir: &Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    let written = Command::new("sh")
        .args(["-c", r#"printf '%s' "$1" > "$0" && chmod 755 "$0""#])
        .arg(&path)
        .arg(format!("#!/bin/sh\n{body}"))
        .status()
        .unwrap();
    assert!(written.success(), "не записать {}", path.display());
    path.to_string_lossy().into_owned()
}

/// Временный исполняемый скрипт вместо внешней команды (hyprctl и т.п.):
/// каталог со скриптом и путь к нему.
pub fn fake_command(name: &str, body: &str) -> (TempDir, String) {
    let dir = TempDir::new(name);
    let path = write_script(&dir, name, body);
    (dir, path)
}

/// Пропуск теста, которому не хватает dbus-daemon; с `SHIFTFIX_TEST_STRICT=1`
/// (так в CI) — падение. Копия `testutil::skip` библиотеки.
pub fn skip(reason: &str) {
    if std::env::var_os("SHIFTFIX_TEST_STRICT").is_some_and(|v| v == "1") {
        panic!("{reason}, а пропуск запрещён: SHIFTFIX_TEST_STRICT=1");
    }
    eprintln!("— пропуск: {reason}");
}

#[path = "../../testbus.rs"]
mod testbus;
pub use testbus::Bus;
