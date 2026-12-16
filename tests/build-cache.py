#!/usr/bin/env python3
"""Проверка кэша как у install.sh, без установки или изменения исходников."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time


def build(src, env, offline, label):
    cmd = ["cargo", "build", "--profile", "release-local", "--bins", "--locked",
           "--message-format=json-render-diagnostics"]
    if offline:
        cmd.append("--offline")
    started = time.monotonic()
    run = subprocess.run(cmd, cwd=src, env=env, stdout=subprocess.PIPE,
                         text=True, check=True)
    artifacts = [row for row in map(json.loads, run.stdout.splitlines())
                 if row.get("reason") == "compiler-artifact"]
    names = {row["target"]["name"] for row in artifacts}
    if not {"shiftfix_core", "shiftfix", "shiftfix-gui"}.issubset(names):
        raise SystemExit("Cargo не сообщил о ядре и обоих исполняемых файлах")
    dirty = [row["target"]["name"] for row in artifacts if not row["fresh"]]
    seconds = time.monotonic() - started
    print(f"{label}: {seconds:.2f} с, {len(artifacts) - len(dirty)} из кэша, "
          f"{len(dirty)} собрано", flush=True)
    return sorted(dirty)


def expect(dirty, *targets):
    if dirty != sorted(targets):
        raise SystemExit(f"Ожидалось собрать {targets}, собрано {dirty}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true", help="не скачивать зависимости")
    parser.add_argument("--target-dir", type=Path, help="явный кэш для сборки стенда")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]

    with tempfile.TemporaryDirectory(prefix="shiftfix-build-cache-") as directory:
        test = Path(directory)
        src = test / "source"
        src.mkdir()
        for name in ("Cargo.toml", "Cargo.lock"):
            shutil.copyfile(root / name, src / name)
        for name in ("src", "assets", "tests"):
            shutil.copytree(root / name, src / name)
        target = args.target_dir.resolve() if args.target_dir else test / "target"
        env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(target))
        env.pop("CARGO_BUILD_TARGET", None)
        build(src, env, args.offline, "Первый запуск")
        expect(build(src, env, args.offline, "Без изменений"))

        cli = src / "src/bin/shiftfix/main.rs"
        cli.write_text(cli.read_text().replace(
            'println!("shiftfix {VERSION}");', 'println!("{}", "cache-probe");'
        ))
        expect(build(src, env, args.offline, "Изменение только CLI"), "shiftfix")
        cli_version = subprocess.check_output(
            [target / "release-local" / "shiftfix", "--version"], env=env, text=True
        ).strip()
        if cli_version != "cache-probe":
            raise SystemExit(f"Собран не тот CLI: {cli_version}")
        # Вернуть настоящую команду --version и один раз обновить её результат.
        shutil.copyfile(root / "src/bin/shiftfix/main.rs", cli)
        expect(build(src, env, args.offline, "Возврат CLI"), "shiftfix")

        manifest = src / "Cargo.toml"
        lock = src / "Cargo.lock"
        pattern = r'(?<=name = "shiftfix"\nversion = ")[^"]+'
        version = "1000.0.1"
        for path in (manifest, lock):
            data, n = re.subn(pattern, version, path.read_text())
            if n != 1:
                raise SystemExit(f"Не нашли номер приложения в {path.name}")
            path.write_text(data)
        expect(build(src, env, args.offline, "Изменение только версии"), "shiftfix", "shiftfix-gui")
        for program in ("shiftfix", "shiftfix-gui"):
            command = [target / "release-local" / program, "--version"]
            out = subprocess.check_output(command, env=env, text=True).strip()
            if out != f"{program} {version}":
                raise SystemExit(f"Неожиданная версия: {out}")
        expect(build(src, env, args.offline, "Повтор после обновления"))

        core = src / "src/daemon/mod.rs"
        core.write_text(core.read_text().replace("конфиг перечитан", "конфиг загружен"))
        expect(build(src, env, args.offline, "Изменение ядра"),
               "shiftfix_core", "shiftfix", "shiftfix-gui")


if __name__ == "__main__":
    main()
