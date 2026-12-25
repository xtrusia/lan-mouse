#!/bin/bash
# Installs the lan-mouse binary next to this script, connects it to one Windows
# device and starts it at every login.
set -euo pipefail

label=local.lan-mouse-daemon
port=4242
source="$(cd "$(dirname "$0")" && pwd)/lan-mouse"
program_dir="$HOME/Library/Application Support/Lan Mouse"
program="$program_dir/lan-mouse"
config="$HOME/.config/lan-mouse/config.toml"
agent="$HOME/Library/LaunchAgents/$label.plist"
log="$HOME/Library/Logs/lan-mouse.log"
domain="gui/$(id -u)"

usage() {
    cat <<USAGE
Usage: $(basename "$0") [OPTIONS]
       $(basename "$0") --uninstall

Without options the script asks for the other device.
  --peer ADDRESS[,ADDRESS] --fingerprint FINGERPRINT [--name NAME]
                                    connect to this device instead of the current one
  --position left|right|top|bottom  position of the other device
  --clipboard true|false            share the clipboard
USAGE
}

fail() {
    echo "ERROR: $*" >&2
    exit 1
}

stop_daemon() {
    launchctl bootout "$domain/$label" 2>/dev/null || true
    for _ in {1..20}; do
        launchctl print "$domain/$label" >/dev/null 2>&1 || return 0
        sleep 0.5
    done
    fail "$label is still running"
}

# wait up to $2 seconds until the log contains $1
wait_for_log() {
    for ((i = 0; i < $2 * 2; i++)); do
        if grep -qE "$1" "$log"; then return 0; fi
        sleep 0.5
    done
    return 1
}

# launchd job $1 that runs lan-mouse with the argument $2, $3: restart it
write_agent() {
    cat <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>$1</string>
    <key>ProgramArguments</key>
    <array>
        <string>$program</string>
        <string>$2</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <$3/>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>StandardOutPath</key>
    <string>$log</string>
    <key>StandardErrorPath</key>
    <string>$log</string>
</dict>
</plist>
PLIST
}

restart_daemon() {
    : > "$log"
    launchctl kickstart -k "$domain/$label" >/dev/null
}

# copy the program, but do not replace the running one yet
prepare_program() {
    [ -f "$source" ] || fail "$source not found, extract the release archive next to this script"
    # our own daemon may hold the port
    if ! launchctl print "$domain/$label" >/dev/null 2>&1; then
        if lsof -nP -iUDP:$port | grep "\*:$port" >&2; then
            fail "UDP port $port is in use, stop the program listed above first"
        fi
    fi
    mkdir -p "$program_dir" "$(dirname "$agent")" "$(dirname "$log")"
    cp "$source" "$program.new"
    chmod 755 "$program.new"
    xattr -d com.apple.quarantine "$program.new" 2>/dev/null || true
    # Previous ad-hoc builds have only a per-build hash. Once the daemon
    # has a signing identity, verify continuity before stopping it.
    if [ -f "$program" ]; then
        local requirement
        requirement=$(codesign -dr- "$program" 2>&1 | sed -n 's/^designated => //p') ||
            fail "cannot read the installed daemon signature"
        if [[ "$requirement" == 'identifier "local.lan-mouse-daemon" and '* ]]; then
            codesign --verify --strict -R="$requirement" "$program.new" ||
                fail "the update does not match the installed Lan Mouse signing identity"
        fi
    fi
    "$program.new" --version >/dev/null || fail "this binary does not run on this Mac"
}

# change the configuration with the given options and print it as JSON
configure() {
    "$program.new" configure "$@"
}

show_identity() {
    local interface
    interface=$(route -n get default 2>/dev/null | awk '/interface:/ {print $2}')
    echo
    echo "Enter these values on the other device:"
    echo "  address:     $(ipconfig getifaddr "$interface" || echo unknown)"
    echo "  fingerprint: $(configure | sed -E 's/.*"fingerprint":"([^"]*)".*/\1/')"
    echo
}

ask_for_peer() {
    local peer fingerprint position
    read -r -p "Address of the other device (empty to keep the current configuration): " peer
    [ -n "$peer" ] || return 0
    read -r -p "Fingerprint of the other device: " fingerprint
    read -r -p "Position of the other device (left, right, top, bottom): " position
    options=(--peer "$peer" --fingerprint "$fingerprint" --position "$position")
}

change_config() {
    local backup=
    if [ -f "$config" ]; then
        backup="$config.$(date +%Y%m%d%H%M%S)"
        cp "$config" "$backup"
    fi
    if ! configure "$@" >/dev/null; then
        if [ -n "$backup" ]; then rm "$backup"; fi
        fail "the configuration was not changed"
    fi
    if [ -n "$backup" ]; then echo "Previous configuration: $backup"; fi
}

start_daemon() {
    stop_daemon
    # an unchanged binary keeps its Accessibility permission
    if cmp -s "$program.new" "$program"; then
        rm "$program.new"
    else
        mv "$program.new" "$program"
    fi

    write_agent "$label" daemon true > "$agent"
    : > "$log"
    launchctl bootstrap "$domain" "$agent"
    wait_for_log 'certificate fingerprint: ' 15 || fail "Lan Mouse did not start, see $log"
}

# list lan-mouse in the settings, so that the user only has to enable it
request_permission() {
    local job="$label-permission"
    write_agent "$job" request-permission false > "$program_dir/permission.plist"
    launchctl bootstrap "$domain" "$program_dir/permission.plist"
    wait_for_log 'accessibility permission: ' 5 || true
    launchctl bootout "$domain/$job" 2>/dev/null || true
    rm "$program_dir/permission.plist"
}

wait_for_permission() {
    local asked=
    for _ in {1..60}; do
        if ! wait_for_log 'using capture backend|permission is required' 15; then
            fail "Lan Mouse cannot capture input, see $log"
        fi
        if grep -q 'using capture backend' "$log"; then return 0; fi
        if [ -z "$asked" ]; then
            asked=1
            request_permission
            open "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            echo "Enable lan-mouse under System Settings > Privacy & Security > Accessibility."
            echo "If it is already enabled, remove it from the list and add this file:"
            echo "  $program"
            echo "Waiting for the permission ..."
        fi
        sleep 5
        # the permission is only read when the daemon starts
        restart_daemon
    done
    fail "no Accessibility permission yet, run this script again after enabling it"
}

uninstall_daemon() {
    stop_daemon
    rm -f "$agent" "$program" "$program.new"
    if [ -d "$program_dir" ]; then rmdir "$program_dir"; fi
    echo "Lan Mouse is removed. Configuration and certificate are still in $(dirname "$config")."
}

options=()
uninstall=
while [ $# -gt 0 ]; do
    case "$1" in
    --peer | --fingerprint | --position | --name | --clipboard)
        options+=("$1" "${2:?missing value}")
        shift 2
        ;;
    --uninstall) uninstall=1; shift ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
    esac
done

[ "$(id -u)" -ne 0 ] || fail "run this script as the logged-in user, without sudo"
if [ -n "$uninstall" ]; then
    uninstall_daemon
    exit 0
fi

prepare_program
if [ ${#options[@]} -eq 0 ] && [ -t 0 ]; then
    show_identity
    ask_for_peer
fi
if [ ${#options[@]} -gt 0 ]; then change_config "${options[@]}"; fi
start_daemon
wait_for_permission
echo "Lan Mouse is running and starts at every login. Log: $log"
