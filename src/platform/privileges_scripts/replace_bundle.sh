# Executed by update.scpt after administrator approval.
set -eu
source=$1
bundle=$2
name=$3
manage=$4
label=$5
uids=$6
daemon_body=$7
agent_body=$8
case "$label" in ''|*/*|.|..) exit 1;; esac
case "$name" in ''|*/*|.|..) exit 1;; esac
[ -d "$source" ] && [ ! -L "$source" ] && [ ! -L "$bundle" ] || exit 1
if [ -e "$bundle" ]; then [ -d "$bundle" ] || exit 1; fi
daemon="/Library/LaunchDaemons/${label}_service.plist"
agent="/Library/LaunchAgents/${label}_server.plist"
# A fixed transaction directory also prevents concurrent updates. Preserve the
# backup after a power failure instead of silently overwriting the last copy.
txn="${bundle}.neardesk-update"
umask 022
mkdir -m 700 "$txn" || { echo "Inspect unfinished update at $txn" >&2; exit 1; }
swap_started=0
services_touched=0
daemon_loaded=0
agent_domains=''
rollback() {
    status=$?
    trap - EXIT HUP INT TERM
    if [ "$status" -ne 0 ]; then
        set +e
        recovery=0
        if [ "$services_touched" = 1 ]; then
            launchctl bootout "system/${label}_service" 2>/dev/null
            for domain in $agent_domains; do launchctl bootout "$domain/${label}_server" 2>/dev/null; done
        fi
        if [ "$swap_started" = 1 ] && [ ! -e "$txn/new" ] && [ -d "$bundle" ]; then
            mv "$bundle" "$txn/failed" || recovery=1
        fi
        if [ -d "$txn/previous" ]; then
            if [ -e "$bundle" ] || [ -L "$bundle" ]; then recovery=1
            else mv "$txn/previous" "$bundle" || recovery=1; fi
        fi
        if [ "$services_touched" = 1 ]; then
            cp -p "$txn/daemon.old" "$daemon" || recovery=1
            cp -p "$txn/agent.old" "$agent" || recovery=1
            if [ "$daemon_loaded" = 1 ]; then launchctl bootstrap system "$daemon" || recovery=1; fi
            for domain in $agent_domains; do launchctl bootstrap "$domain" "$agent" || recovery=1; done
        fi
        if [ "$recovery" != 0 ]; then echo "Recovery files retained at $txn" >&2; exit "$status"; fi
    fi
    rm -rf "$txn"
    exit "$status"
}
trap rollback EXIT
trap 'exit 1' HUP INT TERM
ditto --noacl "$source" "$txn/new"
for dir in "$txn/new" "$txn/new/Contents" "$txn/new/Contents/MacOS"; do
    [ -d "$dir" ] && [ ! -L "$dir" ] || exit 1
done
[ -f "$txn/new/Contents/MacOS/$name" ] && [ -x "$txn/new/Contents/MacOS/$name" ] || exit 1
[ -f "$txn/new/Contents/Info.plist" ]
new_id=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$txn/new/Contents/Info.plist")
[ -n "$new_id" ]
if [ -d "$bundle" ]; then
    old_id=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$bundle/Contents/Info.plist")
    [ "$new_id" = "$old_id" ] || { echo 'The application bundle identifier changed' >&2; exit 1; }
    if ! LC_ALL=C codesign -dv --verbose=4 "$bundle" >"$txn/signature" 2>&1; then
        grep -Fq 'code object is not signed at all' "$txn/signature" || exit 1
    fi
    if grep -Eq '^TeamIdentifier=[A-Za-z0-9]+$' "$txn/signature"; then
        codesign -d -r- "$bundle" >"$txn/requirement" 2>&1
        requirement=$(sed -n 's/^designated => //p' "$txn/requirement")
        [ -n "$requirement" ] && codesign --verify --deep --strict -R="$requirement" "$txn/new" || exit 1
    fi
fi
# Framework links must still resolve inside the framework after the bundle moves.
find "$txn/new" -type l -exec /usr/bin/perl -MCwd=abs_path -e '
    for my $link (@ARGV) {
        my ($framework) = $link =~ m{^(.+?[.]framework)/};
        my $target = readlink $link;
        my $resolved = abs_path($link);
        exit 1 unless defined $framework && defined $target && $target !~ m{^/}
            && defined $resolved && index($resolved, "$framework/") == 0;
    }
' {} +
chown -R -P root:wheel "$txn/new"
chmod -R -P go-w "$txn/new"
if [ "$manage" = 1 ]; then
    [ -f "$txn/new/Contents/MacOS/service" ] && [ -x "$txn/new/Contents/MacOS/service" ] || exit 1
    [ -f "$daemon" ] && [ ! -L "$daemon" ] && [ -f "$agent" ] && [ ! -L "$agent" ] || exit 1
    cp -p "$daemon" "$txn/daemon.old"
    cp -p "$agent" "$txn/agent.old"
    printf '%s\n' "$daemon_body" > "$txn/daemon.new"
    printf '%s\n' "$agent_body" > "$txn/agent.new"
    plutil -lint "$txn/daemon.new" "$txn/agent.new" >/dev/null
    if launchctl print "system/${label}_service" >/dev/null 2>&1; then daemon_loaded=1; fi
    for uid in $uids; do
        case "$uid" in ''|*[!0-9]*) exit 1;; esac
        domains="gui/$uid user/$uid"
        if [ "$uid" = 0 ]; then
            asid=$(launchctl print user/0 2>/dev/null | awk '/^[[:space:]]*asid = [0-9]+[[:space:]]*$/ {print $3; exit}')
            domains="user/0"
            if [ -n "$asid" ]; then domains="login/$asid $domains"; fi
        fi
        for domain in $domains; do
            if launchctl print "$domain/${label}_server" >/dev/null 2>&1; then
                agent_domains="$agent_domains $domain"
                break
            fi
        done
    done
    services_touched=1
    if [ "$daemon_loaded" = 1 ]; then launchctl bootout "system/${label}_service"; fi
    for domain in $agent_domains; do launchctl bootout "$domain/${label}_server"; done
fi
swap_started=1
if [ -d "$bundle" ]; then mv "$bundle" "$txn/previous"; fi
mv "$txn/new" "$bundle"
if [ "$manage" = 1 ]; then
    install -m 644 -o root -g wheel "$txn/daemon.new" "$daemon"
    install -m 644 -o root -g wheel "$txn/agent.new" "$agent"
    if [ "$daemon_loaded" = 1 ]; then launchctl bootstrap system "$daemon"; fi
    for domain in $agent_domains; do launchctl bootstrap "$domain" "$agent"; done
fi
