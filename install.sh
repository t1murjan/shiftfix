#!/usr/bin/env bash
# Установка и обновление shiftfix для текущего пользователя — один скрипт.
#   ./install.sh              — установить, обновить или проверить, что всё на месте
#   ./install.sh --uninstall  — удалить (то же, что ./uninstall.sh)
# Повторный запуск ничего не ломает: меняется только то, что отличается.
# Пакеты ставятся сами в Arch/CachyOS/Manjaro, Debian/Ubuntu/Mint, Fedora и openSUSE.
# Этапы по порядку — в main в конце файла.
set -euo pipefail
HERE="$(dirname "$(readlink -f "$0")")"
# shellcheck source=scripts/common.sh
source "$HERE/scripts/common.sh"
cd "$HERE"

usage() {
    cat <<'EOF'
Использование: ./install.sh [ПАРАМЕТРЫ]

Собирает shiftfix и ставит его в ~/.local/bin, а если он уже стоит — обновляет.
Сначала сборка: если она не удалась, установленная версия остаётся как была.
Настройки (~/.config/shiftfix/config.toml) не перезаписываются никогда.
Работавшая служба перезапускается при замене её бинарника. Выключенный
автозапуск остаётся выключенным. sudo нужен только для недостающего: пакетов,
правила udev для /dev/uinput и группы input.

  -y, --yes        не спрашивать (более старая версия, Rust через rustup)
  --uninstall      удалить shiftfix — то же, что ./uninstall.sh (его параметры)
  -h, --help       эта справка
EOF
}

# Параметры. --uninstall передаёт остальные параметры uninstall.sh.
parse_args() {
    local arg other rest=()
    for arg in "$@"; do
        if [[ $arg == --uninstall ]]; then
            for other in "$@"; do
                if [[ $other != --uninstall ]]; then rest+=("$other"); fi
            done
            exec ./uninstall.sh "${rest[@]}"
        fi
    done
    for arg in "$@"; do
        case $arg in
        -y | --yes) yes=1 ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            printf 'install.sh: неизвестный параметр %s\n\n' "$arg" >&2
            usage >&2
            exit 2
            ;;
        esac
    done
}

# Где и от кого запущен скрипт.
check_system() {
    check_user "Запускайте install.sh от своего пользователя, без sudo: служба, конфиг и" \
        "бинарники ставятся в домашний каталог, а sudo скрипт попросит сам."
    if [[ -e /etc/NIXOS ]] || grep -qs '^ID=nixos' /etc/os-release; then
        cat >&2 <<'EOF'
В NixOS этот скрипт не подходит: /etc и пакеты задаются конфигурацией системы.
Добавьте в configuration.nix:
    hardware.uinput.enable = true;          # /dev/uinput для группы uinput
    users.users.<вы>.extraGroups = [ "input" "uinput" ];
    environment.systemPackages = with pkgs; [ wl-clipboard xclip libnotify ];
Затем соберите shiftfix (cargo build --release) в nix-shell с rustc, cargo и gcc
и запустите юнит из `target/release/shiftfix --print-unit`.
EOF
        exit 1
    fi
    if [[ ! -f Cargo.toml ]]; then
        echo "install.sh: рядом нет Cargo.toml — запускайте скрипт из папки проекта shiftfix" >&2
        exit 1
    fi
}

# Помощники; общие с uninstall.sh — в scripts/common.sh.

version_ok() { # $1 >= $2
    [[ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -1)" == "$2" ]]
}
rust_ok() {
    have cargo && have rustc && version_ok "$(rustc --version | awk '{print $2}')" "$MIN_RUST"
}
# Значение ключа из [package] в Cargo.toml: версия одна — там.
package_field() {
    awk -F'"' -v key="$1" '
        /^\[/ { pkg = ($0 == "[package]") }
        pkg && $1 ~ "^" key " *= *$" { print $2; exit }' Cargo.toml
}

# Файл блокировки держит живой процесс (служба и окно держат свой flock).
held() { [[ -e $1 ]] && have flock && ! flock -n "$1" true 2>/dev/null; }
daemon_running() {
    held "$DAEMON_LOCK" || { have pgrep && pgrep -x -u "$MY_UID" shiftfix >/dev/null; }
}
gui_running() {
    held "$GUI_LOCK" || { have pgrep && pgrep -x -u "$MY_UID" shiftfix-gui >/dev/null; }
}
# Команда, но не дольше $1 секунд (если есть timeout).
bounded() {
    local secs=$1
    shift
    if have timeout; then timeout "$secs" "$@"; else "$@"; fi
}
# Запустить отдельно от скрипта и терминала; блокировку install.sh (fd 9) не передаём.
launch() {
    (cd "$HOME" && exec setsid -f "$@" >/dev/null 2>&1 </dev/null 9>&-)
}
# Запустить службу: через systemd или процессом — когда прежний отпустит блокировку.
start_daemon() { # $1 — systemd или process
    if [[ $1 == systemd ]]; then
        systemctl --user start shiftfix.service
    else
        wait_for 30 not held "$DAEMON_LOCK"
        launch "$BIN/shiftfix"
    fi
}
# Открыть окно — когда прежнее отпустит блокировку.
open_gui() {
    wait_for 30 not held "$GUI_LOCK"
    launch "$BIN/shiftfix-gui"
}
installed_version() {
    local out=
    if [[ -e $BIN/shiftfix || -L $BIN/shiftfix ]]; then
        out="$(bounded 5 "$BIN/shiftfix" --version 2>/dev/null)" || out=
        out="${out#shiftfix }"
        [[ $out =~ ^[0-9]+(\.[0-9A-Za-z+~-]+)*$ ]] || out="?"
    fi
    printf '%s' "$out"
}
status_ok() { "$BIN/shiftfix" --status >/dev/null 2>&1; }
# Файлы совпадают; cmp (diffutils) есть не везде — тогда по sha256.
same_file() {
    if have cmp; then
        cmp -s -- "$1" "$2"
    else
        [[ -f $2 && "$(sha256sum <"$1")" == "$(sha256sum <"$2")" ]]
    fi
}
# Путь для Exec= по спецификации Desktop Entry — как desktop_exec в src/service.rs:
# % удваивается; со служебными символами путь берётся в кавычки, " ` $ \ в них
# экранируются, и обратная косая черта удваивается ещё раз (так значение читается из файла).
desktop_exec() {
    local path=${1//'%'/'%%'} reserved=$' \t\n\r"\'\\><~|&;$*?#()`'
    if [[ $path != *["$reserved"]* ]]; then
        printf '%s' "$path"
        return
    fi
    path=${path//"\\"/"\\\\\\\\"}
    path=${path//'"'/'\\"'}
    path=${path//'`'/'\\`'}
    path=${path//'$'/'\\$'}
    path=${path//$'\n'/'\n'}
    path=${path//$'\t'/'\t'}
    path=${path//$'\r'/'\r'}
    printf '"%s"' "$path"
}
# Автозапуск сеанса есть и не выключен (KDE и GNOME выключают его строкой в файле).
autostart_on() {
    [[ -e $AUTOSTART ]] && ! grep -Eqs '^(Hidden=true|X-GNOME-Autostart-enabled=false)' "$AUTOSTART"
}

# Записать файл атомарно: временный рядом и mv — оборванная запись не оставит полфайла.
# Временные файлы — в temps: их убирает cleanup.
put() { # $1 — источник, $2 — куда, $3 — права
    local tmp
    tmp="$(dirname -- "$2")/.$(basename -- "$2").new.$$"
    temps+=("$tmp")
    install -m "$3" -- "$1" "$tmp"
    mv -fT -- "$tmp" "$2"
}
put_text() { # $1 — куда, $2 — текст
    local tmp
    tmp="$(dirname -- "$1")/.$(basename -- "$1").new.$$"
    temps+=("$tmp")
    printf '%s\n' "$2" >"$tmp"
    mv -fT -- "$tmp" "$1"
}

package_of() { # $1 — менеджер пакетов, $2 — недостающая команда
    case $2 in
    wl-paste | wl-copy) echo wl-clipboard ;;
    xclip) echo xclip ;;
    notify-send)
        case $1 in
        apt-get) echo libnotify-bin ;;
        zypper) echo libnotify-tools ;;
        *) echo libnotify ;;
        esac
        ;;
    cc)
        case $1 in
        pacman) echo base-devel ;;
        apt-get) echo build-essential ;;
        *) echo gcc ;;
        esac
        ;;
    esac
}

# Если скрипт оборвётся после остановки службы, запустить её снова — старую или новую.
# Сначала запуск, потом сообщение: терминал может быть уже закрыт, а tee — убит тем же
# Ctrl+C. Повторный Ctrl+C и ошибки записи здесь уже ничего не прерывают.
cleanup() {
    local how=process
    trap '' INT TERM HUP PIPE
    set +e
    if ((stopped && !daemon_restarted && (was_active || was_proc))); then
        daemon_restarted=1
        if ((was_active)); then how=systemd; fi
        start_daemon "$how" >/dev/null 2>&1
        { echo "install.sh: прервано — служба запущена снова"; } >&2 2>/dev/null
    fi
    if [[ -e $INCOMPLETE ]]; then
        { echo "install.sh: установка не закончена — запустите install.sh снова, он доделает"; } >&2 2>/dev/null
    fi
    if ((stopped && gui_closed && !gui_reopened)) && [[ -n ${WAYLAND_DISPLAY:-}${DISPLAY:-} ]]; then
        gui_reopened=1
        open_gui
    fi
    if ((${#temps[@]})); then rm -f -- "${temps[@]}"; fi
}

# Версия в Cargo.toml и установленная: установка, обновление, та же или
# более старая (тогда — вопрос).
check_versions() {
    local headline
    NEW="$(package_field version)"
    MIN_RUST="$(package_field rust-version)"
    if [[ -z $NEW || -z $MIN_RUST ]]; then
        echo "install.sh: в Cargo.toml не найдены version и rust-version" >&2
        exit 1
    fi

    OLD="$(installed_version)"
    OLD_TEXT="${OLD/#\?/(неизвестная)}"
    if [[ -z $OLD ]]; then
        mode=install
        headline="установка $NEW"
    elif [[ -e $INCOMPLETE ]]; then
        # Первая установка оборвалась: программы уже стоят, но автозапуск мог не
        # включиться, а служба — не запуститься. Доделываем как первую.
        mode=install resume=1
        headline="установка $NEW — прошлая не закончилась, доделываю"
    elif [[ $OLD == "?" ]]; then
        mode=update
        headline="обновление: установленная версия неизвестна → $NEW"
    elif [[ $OLD == "$NEW" ]]; then
        mode=same
        headline="уже установлена $NEW — проверяю, всё ли на месте"
    elif version_ok "$OLD" "$NEW"; then
        mode=downgrade
        headline="установлена более новая версия: $OLD → $NEW"
    else
        mode=update
        headline="обновление $OLD → $NEW"
    fi
    printf '\033[1mshiftfix: %s\033[0m\n' "$headline"
    if [[ $mode == downgrade ]]; then
        if ! ask "Поставить $NEW вместо более новой $OLD?" n; then
            echo "Ничего не изменено."
            exit 0
        fi
    fi
}

# Недостающие команды и Rust; sudo — только если чего-то нет.
install_dependencies() {
    step "Зависимости"
    local cargo_home="${CARGO_HOME:-$HOME/.cargo}"
    if ! rust_ok && [[ -f $cargo_home/env ]]; then
        # shellcheck source=/dev/null
        source "$cargo_home/env"
    fi
    install_packages "$(detect_package_manager)"
    if ! have cc; then
        note "Нет компилятора C (cc): он нужен Rust для сборки. Поставьте gcc или clang и запустите снова."
        exit 1
    fi
    ensure_rust "$cargo_home"
}

# Пакетный менеджер: pacman, apt-get, dnf, zypper, ostree или пусто — неизвестный.
detect_package_manager() {
    local candidate
    if have pacman; then
        echo pacman
    elif [[ -e /run/ostree-booted ]]; then
        echo ostree # Silverblue, Kinoite, Bazzite…: пакеты слоями rpm-ostree требуют перезагрузки
    else
        for candidate in apt-get dnf zypper; do
            if have "$candidate"; then
                echo "$candidate"
                break
            fi
        done
    fi
}

# Пакеты с недостающими командами (и Rust в Arch); $1 — пакетный менеджер.
install_packages() {
    local pm=$1 tool pkg missing=() pkgs=()
    for tool in wl-paste wl-copy xclip notify-send cc; do
        if ! have "$tool"; then
            missing+=("$tool")
            pkg="$(package_of "$pm" "$tool")"
            if [[ " ${pkgs[*]} " != *" $pkg "* ]]; then pkgs+=("$pkg"); fi
        fi
    done
    # Пакет rust конфликтует с rustup: при rustup свежий Rust ставится через него.
    if [[ $pm == pacman ]] && ! rust_ok && ! have rustup; then pkgs+=(rust); fi
    if ((${#pkgs[@]} == 0)); then
        note "всё на месте"
    elif [[ $pm =~ ^(pacman|apt-get|dnf|zypper)$ ]] && ! have sudo; then
        echo "Нет sudo, чтобы поставить пакеты. Поставьте от root: ${pkgs[*]} — и запустите install.sh снова." >&2
        exit 1
    else
        case $pm in
        pacman) sudo pacman -S --needed --noconfirm "${pkgs[@]}" ;;
        apt-get) sudo apt-get install -y --no-upgrade "${pkgs[@]}" ;;
        dnf) sudo dnf install -y "${pkgs[@]}" ;;
        zypper) sudo zypper install -y "${pkgs[@]}" ;;
        ostree)
            note "Неизменяемая система (ostree), не хватает: ${missing[*]}."
            note "Поставьте ${pkgs[*]} через rpm-ostree install (и перезагрузитесь)"
            note "или соберите shiftfix в toolbox/distrobox."
            ;;
        *) note "Неизвестный пакетный менеджер: поставьте сами ${pkgs[*]} (не хватает: ${missing[*]})." ;;
        esac
    fi
}

# Rust MIN_RUST или новее: через rustup, если он есть, иначе — с вопросом поставить
# rustup; $1 — его каталог (CARGO_HOME).
ensure_rust() {
    local cargo_home=$1
    if ! rust_ok && have rustup; then
        if ! version_ok "$(rustup run stable rustc --version 2>/dev/null | awk '{print $2}')" "$MIN_RUST"; then
            note "Ставлю свежий Rust через rustup — только для сборки shiftfix"
            rustup toolchain install stable --profile minimal 9>&-
        fi
        # Версию по умолчанию не трогаем: у других проектов она может быть выбрана нарочно.
        export RUSTUP_TOOLCHAIN=stable
    fi
    if ! rust_ok; then
        note "Нужен Rust $MIN_RUST или новее (сейчас: $(rustc --version 2>/dev/null || echo нет))."
        if ! have curl; then
            note "Поставьте Rust (https://rustup.rs) или curl и запустите снова."
            exit 1
        fi
        if ! ask "Установить свежий Rust через rustup в $(pretty "$cargo_home")?" y; then exit 1; fi
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs 9>&- | sh -s -- -y --profile minimal 9>&-
        # shellcheck source=/dev/null
        source "$cargo_home/env"
    fi
}

# Куда cargo положил программы (CARGO_TARGET_DIR, build.target-dir, build.target в его
# настройках…), знает только он сам: путь — из его отчёта о сборке ($1, JSON). jq есть
# не везде — достаём регулярным выражением.
find_target() {
    local re='"executable":"([^"\\]*)/shiftfix"'
    if [[ ! $1 =~ $re ]]; then
        echo "install.sh: cargo не сообщил, куда положил shiftfix, — не знаю, что ставить." >&2
        exit 1
    fi
    TARGET=${BASH_REMATCH[1]}
}

# По одному событию compiler-artifact на цель Cargo. Это счётчик целей,
# не файлов .rs: внутри пересобираемой цели ещё работает инкрементальный rustc.
note_build_cache() {
    local fresh=0 rebuilt=0 line
    while IFS= read -r line; do
        [[ $line == *'"reason":"compiler-artifact"'* ]] || continue
        case $line in
        *'"fresh":true'*) ((fresh += 1)) ;;
        *'"fresh":false'*) ((rebuilt += 1)) ;;
        esac
    done <<< "$1"
    if ((fresh || rebuilt)); then
        note "Cargo: из кэша $fresh, собрано $rebuilt (цели сборки)"
    fi
}

# Сборка — до того, как что-то трогать: не удалась — установленное не тронуто.
build() {
    step "Сборка (первый раз — несколько минут)"
    local name got json
    # Отчёт о сборке (JSON) идёт в stdout, ход сборки и ошибки — как обычно, в stderr.
    # Без fd 9: сервер сборки (sccache) живёт дольше скрипта и держал бы блокировку install.sh.
    # Cargo сам определяет, какие зависимости и бинарники нужно пересобрать.
    if ! json="$(cargo build --profile release-local --bins --locked --message-format=json-render-diagnostics 9>&-)"; then
        echo >&2
        if [[ -z $OLD ]]; then
            echo "Сборка не удалась — ничего не установлено." >&2
        else
            echo "Сборка не удалась — установленная версия $OLD_TEXT не тронута." >&2
        fi
        exit 1
    fi
    find_target "$json"
    for name in shiftfix shiftfix-gui; do
        got="$("$TARGET/$name" --version 2>/dev/null)" || got=
        if [[ $got != "$name $NEW" ]]; then
            echo "Собранный $TARGET/$name сообщает «$got», а в Cargo.toml версия $NEW — не ставлю." >&2
            exit 1
        fi
    done
    note_build_cache "$json"
    note "версия сборки: $NEW"
}

# Доступ к /dev/uinput: правило udev, загрузка модуля, группа input —
# только недостающее.
setup_uinput() {
    step "Доступ к /dev/uinput"
    local uinput
    if [[ "$(cat -- "$UDEV_RULE" 2>/dev/null)" != "$UDEV_TEXT" ]]; then need_udev=1; fi
    if [[ "$(cat -- "$MODULES" 2>/dev/null)" != "$MODULES_TEXT" ]]; then need_modules=1; fi
    if ! in_group "$(id -nG "$ME" 2>/dev/null)"; then need_group=1; fi
    # В группе по базе, но не в этом сеансе — значит, добавили недавно.
    if ! in_group "$(id -nG 2>/dev/null)"; then relogin=1; fi
    if ((need_udev + need_modules + need_group == 0)); then
        system_state="уже были"
        note "уже настроено: правило udev, загрузка uinput, группа input"
    else
        system_state="настроены сейчас"
        note "Нужно сделать через sudo:"
        if ((need_udev)); then note "  правило udev $UDEV_RULE — /dev/uinput для группы input"; fi
        if ((need_modules)); then note "  $MODULES — загружать модуль uinput при старте"; fi
        if ((need_group)); then note "  добавить вас ($ME) в группу input — чтение клавиатуры"; fi
        fix_uinput
    fi
    uinput="$(stat -c '%G %a' /dev/uinput 2>/dev/null)" || uinput=
    if [[ -z $uinput ]]; then
        note "Устройства /dev/uinput пока нет — появится после перезагрузки."
    elif [[ $uinput != "input 660" ]]; then
        note "/dev/uinput сейчас: группа и права «$uinput» — правило udev подействует после перезагрузки."
    fi
}

# Через sudo — то, чего не хватает (need_udev, need_modules, need_group).
fix_uinput() {
    if ! have sudo || ! sudo -v; then
        echo "Без sudo не обойтись. Выполните от root и запустите install.sh снова:" >&2
        if ((need_udev)); then echo "  echo '$UDEV_TEXT' > $UDEV_RULE" >&2; fi
        if ((need_modules)); then echo "  echo $MODULES_TEXT > $MODULES" >&2; fi
        if ((need_group)); then echo "  usermod -aG input $ME" >&2; fi
        exit 1
    fi
    if ((need_udev)); then
        sudo mkdir -p "$(dirname "$UDEV_RULE")"
        printf '%s\n' "$UDEV_TEXT" | sudo tee "$UDEV_RULE" >/dev/null
    fi
    if ((need_modules)); then
        sudo mkdir -p "$(dirname "$MODULES")"
        printf '%s\n' "$MODULES_TEXT" | sudo tee "$MODULES" >/dev/null
    fi
    if [[ ! -e /dev/uinput ]] && ((need_modules || need_udev)); then
        sudo modprobe uinput 2>/dev/null || true
    fi
    if ((need_udev)); then
        sudo udevadm control --reload-rules 2>/dev/null || true
        sudo udevadm trigger --sysname-match=uinput 2>/dev/null || true
    fi
    if ((need_group)); then
        # В неизменяемых системах (ostree) системные группы лежат в /usr/lib/group,
        # и usermod их не видит, пока строка не перенесена в /etc/group.
        if ! grep -qs '^input:' /etc/group && grep -qs '^input:' /usr/lib/group; then
            grep '^input:' /usr/lib/group | sudo tee -a /etc/group >/dev/null
        elif ! getent group input >/dev/null; then
            sudo groupadd --system input
        fi
        sudo usermod -aG input "$ME"
        relogin=1
    fi
}

# Какие файлы из FILES отличаются от собранных. Откуда файл и что менять после
# замены — по его роли.
plan_files() {
    local desktop i text gui
    desktop="$(mktemp)"
    temps+=("$desktop")
    # Ярлык — из шаблона с путём к окну. Не через sed: & | \ в пути сломали бы замену.
    text="$(<assets/shiftfix.desktop)"
    gui="$(desktop_exec "$BIN/shiftfix-gui")"
    printf '%s\n' "${text//'@BINDIR@/shiftfix-gui'/"$gui"}" >"$desktop"
    for i in "${!FILES[@]}"; do
        case ${ROLES[i]} in
        daemon | gui) srcs[i]="$TARGET/${FILES[i]##*/}" perms[i]=755 ;;
        icon) srcs[i]="assets/${FILES[i]##*/}" perms[i]=644 ;;
        menu) srcs[i]=$desktop perms[i]=644 ;;
        *)
            echo "install.sh: неизвестная роль ${ROLES[i]} у ${FILES[i]} (scripts/common.sh)" >&2
            exit 1
            ;;
        esac
        # Служба перекрашивает SVG. Повторная установка без перезапуска
        # службы не должна возвращать ему исходный градиент.
        if [[ ${ROLES[i]} == icon && ${FILES[i]##*/} == shiftfix.svg &&
            -f ${FILES[i]} && ! -L ${FILES[i]} ]] &&
            [[ $(head -n 1 "${FILES[i]}") == '<!-- shiftfix: generated icon -->' ]]; then
            continue
        fi
        # Ссылка (например, на target/release) — тоже замена: иначе сравнили бы сборку саму с собой.
        if [[ -L ${FILES[i]} ]] || ! same_file "${srcs[i]}" "${FILES[i]}" ||
            { ((perms[i] == 755)) && [[ ! -x ${FILES[i]} ]]; }; then
            changed+=("$i")
            case ${ROLES[i]} in
            daemon) daemon_changed=1 ;;
            gui) gui_changed=1 ;;
            *) menu_changed=1 ;;
            esac
        fi
    done
    if [[ $mode == same ]] && ((daemon_changed || gui_changed)); then
        note "Файлы $NEW отличаются от собранных — переустановка."
    fi
}

# Остановить службу и окно — только если их программы меняются.
stop_running() {
    if ((daemon_changed)); then
        if user_systemd && systemctl --user is-active --quiet shiftfix.service; then
            was_active=1
        elif daemon_running; then
            was_proc=1
        fi
    fi
    if ((gui_changed)) && gui_running; then gui_closed=1; fi
    if ((was_active || was_proc || gui_closed)); then
        step "Остановка"
        stopped=1
        if ((was_active || was_proc)); then
            if ((was_active)); then systemctl --user stop shiftfix.service 2>/dev/null || true; fi
            if daemon_running; then bounded 5 "$BIN/shiftfix" --quit >/dev/null 2>&1 || true; fi
            if ! wait_for 30 not daemon_running; then terminate shiftfix daemon_running 20; fi
            note "служба остановлена"
        fi
        if ((gui_closed)); then
            note "окно shiftfix закрывается и откроется снова — несохранённые правки настроек пропадут"
            terminate shiftfix-gui gui_running 30
        fi
    fi
}

# Программы, значки, ярлык, путь к исходникам (для окна); конфиг — только если его ещё нет.
install_files() {
    step "Файлы"
    local i text
    if [[ $mode == install ]]; then
        mkdir -p "$(dirname "$INCOMPLETE")"
        : >"$INCOMPLETE"
    fi
    mkdir -p "$BIN" "$ICONS" "$APPS"
    for i in "${changed[@]}"; do
        put "${srcs[i]}" "${FILES[i]}" "${perms[i]}"
        note "$(pretty "${FILES[i]}")"
    done
    if ((${#changed[@]} == 0)); then note "всё как в сборке — ничего не заменялось"; fi
    if ((menu_changed)); then refresh_menu_caches; fi
    if [[ "$(cat -- "$SOURCE_FILE" 2>/dev/null)" != "$HERE" ]]; then
        mkdir -p "$(dirname "$SOURCE_FILE")"
        put_text "$SOURCE_FILE" "$HERE"
    fi

    # Конфиг пользователя не перезаписываем: новых параметров в нём нет — берутся по умолчанию.
    if [[ -e $CONFIG || -L $CONFIG ]]; then
        config_state="сохранены как были (новые параметры — по умолчанию)"
    else
        text="$("$BIN/shiftfix" --print-config)"
        mkdir -p "$(dirname "$CONFIG")"
        put_text "$CONFIG" "$text"
        config_state="созданы"
    fi
}

# Юнит systemd или автозапуск сеанса; выбор пользователя не трогаем.
setup_autostart() {
    if user_systemd; then
        setup_unit
    elif [[ -e $UNIT ]]; then
        autostart_state="юнит systemd есть, но systemd --user сейчас недоступен — не трогаю"
    else
        setup_session_autostart
    fi
}

# Юнит: записать, если текст изменился; включить при первой установке и при переходе
# с автозапуска сеанса.
setup_unit() {
    local new_unit old_unit='' old_wanted='' new_wanted='' unit_existed=0
    new_unit="$("$BIN/shiftfix" --print-unit)"
    if [[ -e $UNIT ]]; then
        unit_existed=1
        old_unit="$(cat -- "$UNIT")"
        old_wanted="$(sed -n 's/^WantedBy=//p' <<<"$old_unit")"
        new_wanted="$(sed -n 's/^WantedBy=//p' <<<"$new_unit")"
        # Вне графического сеанса (ssh, консоль) graphical-session.target не видна —
        # тогда прежний WantedBy вернее нового.
        if [[ -n $old_wanted && $old_wanted != "$new_wanted" ]] &&
            ! systemctl --user is-active --quiet graphical-session.target; then
            new_unit="${new_unit/$'\n'"WantedBy=$new_wanted"/$'\n'"WantedBy=$old_wanted"}"
            new_wanted=$old_wanted
        fi
    fi
    if systemctl --user is-enabled --quiet shiftfix.service 2>/dev/null; then enabled=1; fi
    if [[ $old_unit != "$new_unit" ]]; then
        mkdir -p "$UNITS"
        put_text "$UNIT" "$new_unit"
        systemctl --user daemon-reload
    fi
    if ((unit_existed && enabled)) && [[ $old_wanted != "$new_wanted" ]]; then
        # Цели включённого юнита сменились (проверяем и при доделке установки).
        move_wants "$old_wanted" "$new_wanted"
    elif ((!unit_existed || resume)); then
        # Юнита не было: первая установка или переход с автозапуска сеанса.
        # Или первая установка оборвалась, когда юнит уже был записан.
        if [[ $mode == install ]] || autostart_on; then
            if systemctl --user enable shiftfix.service >/dev/null 2>&1; then
                enabled=1
            else
                note "Автозапуск не включился: systemctl --user enable shiftfix"
            fi
        fi
    fi
    # Службу запускает включённый юнит — второй запуск из автозапуска сеанса не нужен.
    # Юнит выключен (или не включился) — файл автозапуска сеанса не трогаем: его мог
    # записать сеанс без systemd, и иначе не осталось бы никакого автозапуска.
    if ((enabled)); then
        rm -f -- "$AUTOSTART"
        autostart_state="юнит systemd $(pretty "$UNIT") — включён"
    elif autostart_on; then
        autostart_state="автозапуск сеанса $(pretty "$AUTOSTART") — включён (юнит systemd выключен)"
    else
        autostart_state="юнит systemd $(pretty "$UNIT") — выключен (как было)"
    fi
}

# Цели включённого юнита (WantedBy) сменились. Не reenable: он снял бы и ссылки,
# добавленные вручную (add-wants). Убираем только ссылки целей, которых больше нет,
# и добавляем новые.
move_wants() { # $1 — прежние цели, $2 — новые
    local target
    for target in $1; do
        if [[ " $2 " != *" $target "* ]]; then
            rm -f -- "$UNITS/$target.wants/shiftfix.service"
        fi
    done
    systemctl --user enable shiftfix.service >/dev/null 2>&1 || true
    systemctl --user daemon-reload
}

# Без systemd: файл автозапуска сеанса — при первой установке или если он уже есть.
setup_session_autostart() {
    local text
    if [[ -e $AUTOSTART ]] && ! autostart_on; then
        autostart_state="$(pretty "$AUTOSTART") — выключен (как было)"
    elif [[ -e $AUTOSTART || $mode == install ]]; then
        text="$("$BIN/shiftfix" --print-autostart)"
        if [[ "$(cat -- "$AUTOSTART" 2>/dev/null)" != "$text" ]]; then
            mkdir -p "$(dirname "$AUTOSTART")"
            put_text "$AUTOSTART" "$text"
        fi
        autostart_state="автозапуск сеанса $(pretty "$AUTOSTART") — включён"
    else
        # Файл удалили из окна (автозапуск выключен) — не возвращаем.
        autostart_state="выключен (как было)"
    fi
}

# Запустить службу, если она работала (или это первая установка).
start_service() {
    local start='' line
    if ((was_active)); then
        start=systemd
    elif ((was_proc)); then
        # Служба работала сама по себе (автозапуск сеанса), а теперь есть включённый
        # юнит — пусть ею управляет systemd, как и окно.
        if user_systemd && ((enabled)); then start=systemd; else start=process; fi
    elif [[ $mode == install ]] && ((!relogin)); then
        if user_systemd; then start=systemd; else start=process; fi
    fi
    if [[ -n $start ]]; then
        step "Запуск"
        start_daemon "$start" || true
        daemon_restarted=1
        if wait_for 50 status_ok; then
            if ((stopped)); then service_state="перезапущена"; else service_state="запущена"; fi
            line="$("$BIN/shiftfix" --status 2>/dev/null)" || line=
            service_state+=": ${line%%$'\n'*}"
        else
            service_state="не поднялась — что не так, покажет: shiftfix --check"
            if user_systemd; then service_state+=" (журнал: journalctl --user -u shiftfix)"; fi
            if ((relogin)); then service_state+="; скорее всего, нужно перезайти в систему (группа input)"; fi
        fi
        note "служба $service_state"
    elif ((relogin)) && [[ $mode == install ]]; then
        service_state="запустится после перезахода в систему (группа input)"
    elif status_ok; then
        service_state="работает, не перезапускалась"
    else
        service_state="не запущена (и до этого не работала)"
        if user_systemd && systemctl --user is-failed --quiet shiftfix.service; then
            service_state="остановилась с ошибкой — что не так, покажет: shiftfix --check"
        fi
    fi
}

# Открыть окно снова, если его закрывали ради замены.
reopen_gui() {
    if ((gui_closed)); then
        if [[ -n ${WAYLAND_DISPLAY:-}${DISPLAY:-} ]]; then
            open_gui || true
            gui_reopened=1
            gui_state="открыто снова"
        else
            gui_state="было открыто — откройте снова из меню приложений"
        fi
    fi
}

# Итог: что сделано и что осталось как было.
print_summary() {
    local summary programs menu
    step "Итог"
    case $mode in
    install) summary="shiftfix $NEW установлен" ;;
    update) summary="shiftfix обновлён: $OLD_TEXT → $NEW" ;;
    downgrade) summary="shiftfix $NEW поставлен вместо $OLD" ;;
    same)
        if ((daemon_changed || gui_changed)); then
            summary="shiftfix $NEW переустановлен (файлы изменились)"
        elif ((${#changed[@]} || need_udev + need_modules + need_group)); then
            summary="shiftfix $NEW уже был установлен — недостающее поставлено"
        else
            summary="shiftfix $NEW уже установлен — всё на месте, ничего не менялось"
        fi
        ;;
    esac
    printf '\033[1m%s\033[0m\n' "$summary"
    if ((daemon_changed || gui_changed)); then
        programs="обновлены"
        if [[ $mode == install ]]; then programs="установлены"; fi
    else
        programs="без изменений"
    fi
    menu="без изменений"
    if ((menu_changed)); then menu="обновлены"; fi
    note "программы:  $(pretty "$BIN/shiftfix"), shiftfix-gui — $programs"
    note "ярлык и значки: $menu"
    note "настройки:  $(pretty "$CONFIG") — $config_state"
    note "автозапуск: $autostart_state"
    note "система:    правило udev, загрузка uinput, группа input — $system_state"
    note "служба:     $service_state"
    if [[ -n $gui_state ]]; then note "окно:       $gui_state"; fi
    echo
    if ((need_group)); then
        echo "Вас добавили в группу input — перезайдите в систему (или перезагрузитесь)."
    elif ((relogin)); then
        echo "Группа input подействует после перезахода в систему (или перезагрузки)."
    fi
    echo "Откройте «shiftfix» в меню приложений: там настройки, устройства и инструкция."
    [[ ":$PATH:" == *":$BIN:"* ]] || note "Совет: добавьте $BIN в PATH, чтобы команды shiftfix --toggle и --status работали в терминале."
}

main() {
    # Что этапы узнали и сделали, они оставляют в глобальных переменных (пути — в
    # init_paths). Кто пишет → кто читает:
    yes=0                                         # parse_args → ask
    NEW='' OLD='' OLD_TEXT='' MIN_RUST='' mode='' # check_versions → все этапы
    resume=0                                      # check_versions → setup_unit: доделка установки
    TARGET=''                                     # build → plan_files
    need_udev=0 need_modules=0 need_group=0       # setup_uinput → итог
    relogin=0 system_state=''                     # setup_uinput → start_service, итог
    srcs=() perms=() changed=()                   # plan_files → install_files, итог
    daemon_changed=0 gui_changed=0 menu_changed=0 # plan_files → stop_running, install_files, итог
    was_active=0 was_proc=0 gui_closed=0          # stop_running → start_service, reopen_gui, cleanup
    stopped=0                                     # stop_running → start_service, cleanup
    config_state=''                               # install_files → итог
    enabled=0 autostart_state=''                  # setup_autostart → start_service, итог
    service_state='' gui_state=''                 # start_service, reopen_gui → итог
    daemon_restarted=0 gui_reopened=0             # start_service, reopen_gui → cleanup: уже сделано
    temps=()                                      # put, put_text, plan_files → cleanup
    parse_args "$@"
    check_system
    init_paths
    take_lock
    # Ловушки — после блокировки: до неё убирать нечего, а метку незаконченной
    # установки мог положить тот install.sh, что держит блокировку сейчас.
    trap cleanup EXIT
    trap 'exit 130' INT TERM HUP
    trap 'exit 141' PIPE # вывод шёл в tee или head, и тот закрылся
    check_versions
    install_dependencies
    build
    setup_uinput
    plan_files
    stop_running
    install_files
    setup_autostart
    start_service
    reopen_gui
    rm -f -- "$INCOMPLETE" # установка закончена
    print_summary
}

main "$@"
