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
Usage: $(basename "$0") [--peer ADDRESS --fingerprint FINGERPRINT --position SIDE]
       $(basename "$0") --uninstall

SIDE is the position of the other device: left, right, top or bottom.
Without the options the script asks for them.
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

restart_daemon() {
    : > "$log"
    launchctl kickstart -k "$domain/$label" >/dev/null
}

install_daemon() {
    [ -f "$source" ] || fail "$source not found, extract the release archive next to this script"
    stop_daemon
    if lsof -nP -iUDP:$port | grep "\*:$port" >&2; then
        fail "UDP port $port is in use, stop the program listed above first"
    fi

    mkdir -p "$program_dir" "$(dirname "$agent")" "$(dirname "$log")"
    # an unchanged binary keeps its Accessibility permission
    if ! cmp -s "$source" "$program"; then
        cp "$source" "$program.new"
        chmod 755 "$program.new"
        xattr -d com.apple.quarantine "$program.new" 2>/dev/null || true
        "$program.new" --version >/dev/null || fail "this binary does not run on this Mac"
        mv "$program.new" "$program"
    fi

    cat > "$agent" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>$label</string>
    <key>ProgramArguments</key>
    <array>
        <string>$program</string>
        <string>daemon</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>StandardOutPath</key>
    <string>$log</string>
    <key>StandardErrorPath</key>
    <string>$log</string>
</dict>
</plist>
PLIST
    : > "$log"
    launchctl bootstrap "$domain" "$agent"
    wait_for_log 'certificate fingerprint: ' 15 || fail "Lan Mouse did not start, see $log"
}

show_identity() {
    local interface
    interface=$(route -n get default 2>/dev/null | awk '/interface:/ {print $2}')
    echo
    echo "Enter these values on the other device:"
    echo "  address:     $(ipconfig getifaddr "$interface" || echo unknown)"
    echo "  fingerprint: $(sed -n 's/.*certificate fingerprint: //p' "$log" | tail -n 1)"
    echo
}

ask_for_peer() {
    read -r -p "Address of the other device (empty to keep the current configuration): " peer
    [ -n "$peer" ] || return 0
    read -r -p "Fingerprint of the other device: " fingerprint
    read -r -p "Position of the other device (left, right, top, bottom): " position
}

check_peer() {
    fingerprint=$(tr 'A-F' 'a-f' <<< "$fingerprint")
    [[ $peer =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || fail "not an IPv4 address: $peer"
    [[ $fingerprint =~ ^([0-9a-f]{2}:){31}[0-9a-f]{2}$ ]] || fail "not a certificate fingerprint: $fingerprint"
    [[ $position =~ ^(left|right|top|bottom)$ ]] || fail "not a position: $position"
}

write_config() {
    local backup
    backup="$config.$(date +%Y%m%d%H%M%S)"
    cp "$config" "$backup"
    echo "Previous configuration: $backup"
    cat > "$config" <<CONFIG
port = $port
clipboard = "listen"

[[clients]]
ips = ["$peer"]
position = "$position"
activate_on_startup = true

[authorized_fingerprints]
"$fingerprint" = "$peer"
CONFIG
    restart_daemon
    wait_for_log 'activated client' 15 || fail "the configuration was not accepted, see $log"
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
            echo "Add and enable lan-mouse under System Settings > Privacy & Security > Accessibility."
            echo "If lan-mouse is already in the list, remove it and add it again."
            echo "Waiting for the permission ..."
            open "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            open -R "$program"
        fi
        sleep 5
        # the permission is only read when the daemon starts
        restart_daemon
    done
    fail "no Accessibility permission yet, run this script again after enabling it"
}

uninstall_daemon() {
    stop_daemon
    rm -f "$agent" "$program"
    if [ -d "$program_dir" ]; then rmdir "$program_dir"; fi
    echo "Lan Mouse is removed. Configuration and certificate are still in $(dirname "$config")."
}

peer= fingerprint= position= uninstall=
while [ $# -gt 0 ]; do
    case "$1" in
    --peer) peer="${2:?missing value}"; shift 2 ;;
    --fingerprint) fingerprint="${2:?missing value}"; shift 2 ;;
    --position) position="${2:?missing value}"; shift 2 ;;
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
if [ -n "$peer$fingerprint$position" ]; then check_peer; fi

install_daemon
show_identity
if [ -z "$peer" ] && [ -t 0 ]; then
    ask_for_peer
    if [ -n "$peer" ]; then check_peer; fi
fi
if [ -n "$peer" ]; then write_config; fi
wait_for_permission
echo "Lan Mouse is running and starts at every login. Log: $log"
