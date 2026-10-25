#!/bin/bash
# MiniLink: one-time setup for a headless, always-on Mac mini.
# Run this ON THE MAC in Terminal:   bash setup-mac.sh
# It asks for your password once (sudo). Every step is safe to re-run.

set -u
say() { printf '\n\033[1m%s\033[0m\n' "$1"; }
ok()  { printf '  \033[32m✓\033[0m %s\n' "$1"; }
warn(){ printf '  \033[33m!\033[0m %s\n' "$1"; }

if [ "$(uname)" != "Darwin" ]; then
  echo "This script is for macOS. Run it on the Mac mini, not on Windows."
  exit 1
fi

say "MiniLink Mac setup"
sudo -v || { echo "Needs an administrator password."; exit 1; }
# Keep sudo alive while the script runs.
while true; do sudo -n true; sleep 50; kill -0 "$$" 2>/dev/null || exit; done 2>/dev/null &

say "1. Remote Login (SSH): stats, terminal and files"
if sudo systemsetup -getremotelogin 2>/dev/null | grep -q "On"; then
  ok "Already on"
elif sudo systemsetup -setremotelogin on >/dev/null 2>&1; then
  ok "Turned on"
else
  sudo launchctl enable system/com.openssh.sshd 2>/dev/null
  sudo launchctl bootstrap system /System/Library/LaunchDaemons/ssh.plist 2>/dev/null
  if nc -z localhost 22 2>/dev/null; then ok "Turned on"; else
    warn "macOS wouldn't let a script do this. Turn on System Settings → General → Sharing → Remote Login."
  fi
fi

say "2. Screen Sharing: see and control the desktop"
sudo launchctl enable system/com.apple.screensharing 2>/dev/null
sudo launchctl bootstrap system /System/Library/LaunchDaemons/com.apple.screensharing.plist 2>/dev/null
sleep 2
if nc -z localhost 5900 2>/dev/null; then ok "On (port 5900)"; else
  warn "Turn on System Settings → General → Sharing → Screen Sharing."
fi

say "3. Always-on power settings"
sudo pmset -a sleep 0 disksleep 0 womp 1 autorestart 1 tcpkeepalive 1 && ok "Never sleeps, wakes for network, restarts after power failure"
sudo pmset -a displaysleep 10 && ok "Display (virtual) sleeps after 10 min; that's fine headless"
sudo systemsetup -setrestartfreeze on >/dev/null 2>&1 && ok "Restarts automatically if the system freezes"

say "4. Checks"
if fdesetup status 2>/dev/null | grep -q "On"; then
  warn "FileVault is on. After a power cut the Mac may wait for its password before it reconnects."
else
  ok "FileVault is off"
fi
user=$(defaults read /Library/Preferences/com.apple.loginwindow autoLoginUser 2>/dev/null)
if [ -n "$user" ]; then ok "Logs in automatically as $user"; else
  warn "No automatic login. Optional: System Settings → Users & Groups → Automatically log in as…"
fi
warn "For full file access over SSH: Sharing → Remote Login → ⓘ → Allow full disk access for remote users."

say "Your details for MiniLink"
echo "  Address:  $(scutil --get LocalHostName 2>/dev/null).local   ($(ipconfig getifaddr en0 2>/dev/null || ipconfig getifaddr en1 2>/dev/null))"
echo "  Username: $(whoami)"
echo
