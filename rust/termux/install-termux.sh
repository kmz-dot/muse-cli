#!/data/data/com.termux/files/usr/bin/bash
# Install muse (Rust) in Termux on Android.
# Run inside Termux from the extracted zip directory:  bash install-termux.sh
set -euo pipefail
cd "$(dirname "$0")"

echo "== installing muse =="
install -m 0755 muse "$PREFIX/bin/muse"
muse --version

echo "== optional tools (openssh for the RopeaH bridge, git for repo work) =="
pkg install -y openssh git >/dev/null 2>&1 || echo "pkg install skipped/failed — install manually: pkg install openssh git"

mkdir -p "$HOME/.config/muse-cli" "$HOME/.ssh"
chmod 700 "$HOME/.ssh"

cat <<'EOF'

== next steps ==
1. Pick a provider and set up:
     muse auth
   - 9router: paste your 9Router API key
   - ropeah:  bridge to RopeaH on SG2 (needs SSH, step 2)

2. For the ropeah bridge, create an SSH key and an `sg2` alias:
     ssh-keygen -t ed25519 -f ~/.ssh/sg2 -N ""
     cat >> ~/.ssh/config <<'CFG'
   Host sg2
     HostName 54.254.160.149
     User ubuntu
     IdentityFile ~/.ssh/sg2
   CFG
     cat ~/.ssh/sg2.pub
   Send that public key to RopeaH (in chat) and he will add it to SG2.
   Then:  muse --provider ropeah run "say hi"
   Orchestrated (RopeaH plans, free model executes on the phone):
     muse --provider ropeah --mode orchestrated run "create hello.txt"

3. Direct free-model loop (no bridge):
     muse --provider 9router run "create hello.txt with: hi from termux"
EOF
