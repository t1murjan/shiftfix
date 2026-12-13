use super::TempDir;
use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

/// Без servicedirs: иначе шина сама запускала бы настоящие службы, например
/// xdg-desktop-portal. Сокет — в каталоге теста (`{dir}`), он удаляется
/// вместе с каталогом даже после kill.
const BUS_CONFIG: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir={dir}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#;

/// Отдельная шина DBus на время теста; при выходе (и при панике) — kill и
/// wait, каталог теста удаляется.
pub struct Bus {
    child: Child,
    /// Каталог теста: в нём сокет шины, тест может класть туда свои файлы.
    #[allow(dead_code)] // Библиотека только удерживает каталог до остановки шины.
    pub dir: TempDir,
    pub address: String,
}

impl Bus {
    /// `None` — dbus-daemon нет.
    pub fn start() -> Option<Bus> {
        let dir = TempDir::new("bus");
        let config = dir.join("bus.conf");
        let text = BUS_CONFIG.replace("{dir}", &dir.display().to_string());
        fs::write(&config, text).unwrap();
        let child = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let mut bus = Bus {
            child,
            dir,
            address: String::new(),
        };
        let stdout = bus.child.stdout.take().unwrap();
        BufReader::new(stdout).read_line(&mut bus.address).unwrap();
        bus.address = bus.address.trim().to_owned();
        assert!(!bus.address.is_empty(), "dbus-daemon не сообщил адрес");
        Some(bus)
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Каталог теста удалит поле `dir` — уже после этого.
    }
}
