//! Определение foreground-приложения известного терминала по его потомкам.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::engine::TerminalApp;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Shell,
    Launcher,
    OpenCode,
    Other,
}

#[derive(PartialEq, Eq)]
struct Process {
    parent: u32,
    group: u32,
    tty: i32,
    foreground: i32,
    started: u64,
    kind: Kind,
    defunct: bool,
}

impl Process {
    fn parse(stat: &[u8]) -> Option<Self> {
        // comm может содержать пробелы, правые скобки и невалидный UTF-8.
        let name_start = stat.iter().position(|&b| b == b'(')? + 1;
        let name_end = stat.iter().rposition(|&b| b == b')')?;
        let kind = match stat.get(name_start..name_end)? {
            b"bash" | b"zsh" | b"fish" => Kind::Shell,
            b"sh" | b"dash" | b"node" | b"nodejs" | b"bun" => Kind::Launcher,
            b"opencode" => Kind::OpenCode,
            _ => Kind::Other,
        };
        let mut fields = std::str::from_utf8(stat.get(name_end + 1..)?)
            .ok()?
            .split_ascii_whitespace();
        let defunct = matches!(fields.next()?, "Z" | "X" | "x");
        let parent = fields.next()?.parse().ok()?;
        let group = fields.next()?.parse().ok()?;
        fields.next()?; // session
        let tty = fields.next()?.parse().ok()?;
        let foreground = fields.next()?.parse().ok()?;
        let started = fields.nth(13)?.parse().ok()?;
        Some(Self {
            parent,
            group,
            tty,
            foreground,
            started,
            kind,
            defunct,
        })
    }

    fn read(proc: &Path, pid: u32) -> Option<Self> {
        Self::parse(&fs::read(proc.join(pid.to_string()).join("stat")).ok()?)
    }
}

type Processes = HashMap<u32, Process>;

pub(super) fn foreground_app(proc: &Path, emulator: u32) -> Option<(u32, TerminalApp)> {
    let before = Process::read(proc, emulator)?;
    let children_file = proc
        .join(emulator.to_string())
        .join("task")
        .join(emulator.to_string())
        .join("children");
    let processes = if children_file.is_file() {
        read_tree(proc, emulator)?
    } else {
        // На некоторых ядрах task/<tid>/children недоступен. Строим дерево по PPID.
        read_all(proc)?
    };
    if processes.get(&emulator) != Some(&before) {
        return None;
    }
    let (pid, app) = find_app(&processes, emulator)?;
    if Process::read(proc, emulator)? != before
        || processes.get(&pid) != Some(&Process::read(proc, pid)?)
    {
        return None;
    }
    Some((pid, app))
}

fn read_tree(proc: &Path, emulator: u32) -> Option<Processes> {
    let mut processes = Processes::new();
    let mut pending = vec![(emulator, None)];
    while let Some((pid, expected_parent)) = pending.pop() {
        let process = Process::read(proc, pid)?;
        if expected_parent.is_some_and(|parent| parent != process.parent)
            || processes.insert(pid, process).is_some()
        {
            return None;
        }
        let tasks = proc.join(pid.to_string()).join("task");
        for task in fs::read_dir(tasks).ok()? {
            let children = fs::read_to_string(task.ok()?.path().join("children")).ok()?;
            for child in children.split_ascii_whitespace() {
                pending.push((child.parse().ok()?, Some(pid)));
            }
        }
    }
    Some(processes)
}

fn read_all(proc: &Path) -> Option<Processes> {
    let mut processes = Processes::new();
    for entry in fs::read_dir(proc).ok()? {
        let entry = entry.ok()?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        match fs::read(entry.path().join("stat")) {
            Ok(stat) => {
                processes.insert(pid, Process::parse(&stat)?);
            }
            Err(error)
                if error.kind() == ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ESRCH) => {}
            Err(_) => return None,
        }
    }
    Some(processes)
}

fn find_app(processes: &Processes, emulator: u32) -> Option<(u32, TerminalApp)> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, process) in processes {
        children.entry(process.parent).or_default().push(pid);
    }
    let mut seen = HashSet::new();
    let mut pending = vec![emulator];
    let mut terminal = None;
    let mut foreground = Vec::new();
    while let Some(pid) = pending.pop() {
        if !seen.insert(pid) {
            return None;
        }
        pending.extend(children.get(&pid).into_iter().flatten().copied());
        let process = processes.get(&pid)?;
        if pid == emulator || process.defunct || process.tty == 0 {
            continue;
        }
        // tty_nr — Linux new_encode_dev. 3 — старый PTY slave, 136–143 — Unix98.
        let major = (process.tty as u32 >> 8) & 0x0fff;
        let group = u32::try_from(process.foreground)
            .ok()
            .filter(|&group| group != 0)?;
        if !matches!(major, 3 | 136..=143)
            || *terminal.get_or_insert((process.tty, group)) != (process.tty, group)
        {
            return None;
        }
        if process.group == group {
            foreground.push(pid);
        }
    }

    if let &[pid] = foreground.as_slice() {
        let process = &processes[&pid];
        if process.kind == Kind::Shell && process.group == pid {
            return Some((pid, TerminalApp::Shell));
        }
    }

    // У opencode может остаться launcher в той же группе. Допускаем только
    // известные launcher-предки и его собственные одноимённые процессы.
    let opencode = foreground.iter().copied().find(|&pid| {
        processes[&pid].kind == Kind::OpenCode
            && foreground.iter().all(|&other| {
                other == pid
                    || match processes[&other].kind {
                        Kind::OpenCode => is_ancestor(processes, pid, other, emulator),
                        Kind::Shell | Kind::Launcher => {
                            is_ancestor(processes, other, pid, emulator)
                        }
                        Kind::Other => false,
                    }
            })
    })?;
    Some((opencode, TerminalApp::OpenCode))
}

fn is_ancestor(processes: &Processes, ancestor: u32, mut child: u32, emulator: u32) -> bool {
    while child != emulator {
        child = processes[&child].parent;
        if child == ancestor {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    const PTY: i32 = 136 << 8;

    fn stat(pid: u32, name: &str, parent: u32, group: u32, tty: i32, foreground: i32) -> String {
        format!(
            "{pid} ({name}) S {parent} {group} 1 {tty} {foreground} {}99\n",
            "0 ".repeat(13)
        )
    }

    fn set_process(proc: &Path, pid: u32, name: &str, parent: u32, group: u32, tty: i32, fg: i32) {
        let path = proc.join(pid.to_string());
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("stat"), stat(pid, name, parent, group, tty, fg)).unwrap();
    }

    fn set_children(proc: &Path, pid: u32, tid: u32, children: &str) {
        let task = proc.join(format!("{pid}/task/{tid}"));
        fs::create_dir_all(&task).unwrap();
        fs::write(task.join("children"), children).unwrap();
    }

    #[test]
    fn reads_linux_stat_after_the_last_closing_parenthesis() {
        let process =
            Process::parse(stat(23, "work) process", 12, 23, PTY, 23).as_bytes()).unwrap();
        assert_eq!(process.parent, 12);
        assert_eq!(process.group, 23);
        assert_eq!(process.tty, PTY);
        assert_eq!(process.foreground, 23);
        assert_eq!(process.started, 99);
    }

    #[test]
    fn finds_shell_launched_by_worker_thread() {
        let proc = TempDir::new("terminal-worker");
        set_process(&proc, 1, "ghostty", 100, 1, 0, -1);
        set_process(&proc, 2, "zsh", 1, 2, PTY, 2);
        set_children(&proc, 1, 1, "");
        set_children(&proc, 1, 3, "2");
        set_children(&proc, 2, 2, "");
        assert!(matches!(
            foreground_app(&proc, 1),
            Some((2, TerminalApp::Shell))
        ));
    }

    #[test]
    fn finds_opencode_behind_shell_and_node_using_stat_fallback() {
        let proc = TempDir::new("terminal-opencode");
        set_process(&proc, 1, "xfce4-terminal", 100, 1, 0, -1);
        set_process(&proc, 2, "bash", 1, 2, PTY, 3);
        set_process(&proc, 3, "node", 2, 3, PTY, 3);
        set_process(&proc, 4, "opencode", 3, 3, PTY, 3);
        set_process(&proc, 5, "opencode", 4, 3, PTY, 3);
        set_process(&proc, 6, "rg", 4, 6, 0, -1);
        assert!(matches!(
            foreground_app(&proc, 1),
            Some((4, TerminalApp::OpenCode))
        ));

        // Редактор OpenCode унаследовал foreground-группу и может принимать ввод.
        set_process(&proc, 6, "vim", 4, 3, PTY, 3);
        assert!(foreground_app(&proc, 1).is_none());
    }

    #[test]
    fn rejects_other_foreground_app_multiple_ptys_and_missing_stat() {
        let proc = TempDir::new("terminal-ambiguity");
        set_process(&proc, 1, "kitty", 100, 1, 0, -1);
        set_process(&proc, 2, "bash", 1, 2, PTY, 3);
        set_process(&proc, 3, "vim", 2, 3, PTY, 3);
        assert!(foreground_app(&proc, 1).is_none());

        set_process(&proc, 2, "bash", 1, 2, PTY, 2);
        set_process(&proc, 3, "fish", 1, 3, PTY + 1, 3);
        assert!(foreground_app(&proc, 1).is_none());

        set_children(&proc, 1, 1, "999");
        assert!(foreground_app(&proc, 1).is_none());
    }
}
