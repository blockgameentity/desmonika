set -eu
IFS= read -r jit
share="/Volumes/My Shared Files/runner/actions-runner.tar.gz"
for _ in $(seq 60); do [ -f "$share" ] && break; sleep 1; done
mkdir -p "$HOME/actions-runner"
cd "$HOME/actions-runner"
tar xzf "$share"
exec ./run.sh --jitconfig "$jit"
