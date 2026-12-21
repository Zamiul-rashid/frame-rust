#!/usr/bin/env bash
# Runs the ignored WebKitGTK live test of frame-web inside the isolated headless GNOME Shell.
#
#   linux/scripts/web-live-test.sh VIDEO.mp4 [NAME]
#
# Starts a throw-away HTTPS page on loopback (self-signed; only the test accepts it) for the
# redirect checks. Needs openssl, python3 and a video of at least two seconds.
set -euo pipefail

VIDEO="$(realpath "${1:?usage: web-live-test.sh VIDEO.mp4 [NAME]}")"
NAME="${2:-weblive}"
SCRIPTS="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$SCRIPTS/../.." && pwd)"
WORK="$(mktemp -d)"
SERVER=""
cleanup() {
    [[ -n "$SERVER" ]] && kill "$SERVER" 2>/dev/null
    "$SCRIPTS/headless-gnome.sh" stop "$NAME" >/dev/null 2>&1 || true
    rm -rf -- "$WORK"
}
trap cleanup EXIT

mkdir "$WORK/site"
cat >"$WORK/site/remote.html" <<'HTML'
<!doctype html><title>remote</title><body style="background:#a40">remote page<script>
if (location.search === "?hostile") {
  const say = m => window.webkit.messageHandlers.ipc.postMessage(JSON.stringify(m));
  say({ type: "frameStorage", ops: [["hostile", "1"]] });
  say({ type: "listenerRegistered", kind: "media" });
  say({ type: "frameHost", dpr: 7 });
  parent.postMessage("posted", "*");
}
window.leaked = false;
window.frameCount = 0;
const canvas = document.createElement("canvas");
canvas.width = 1920; canvas.height = 1080;
document.addEventListener("DOMContentLoaded", () => document.body.appendChild(canvas));
(function tick() {
  const g = canvas.getContext("2d");
  for (let i = 0; i < 300; i++) {
    g.fillStyle = "hsl(" + (i * 7 + window.frameCount) % 360 + " 80% 50%)";
    g.fillRect(Math.random() * 1920, Math.random() * 1080, 120, 120);
  }
  window.frameCount++; requestAnimationFrame(tick);
})();
window.__frameBridge = {
  dispatchAudio() { window.leaked = true; },
  applyUserProperties() { window.leaked = true; },
  setMuted() {}, setPaused() {}
};
window.ipc && window.ipc.postMessage(JSON.stringify({ type: "listenerRegistered", kind: "media" }));
window.webkit.messageHandlers.ipc.postMessage(
  JSON.stringify({ type: "frameStorage", ops: [["remote", "1"]] }));
window.storageResult = "pending";
fetch(new URL("/__frame_storage", new URLSearchParams(location.search).get("asset")),
    { credentials: "include" })
  .then(r => window.storageResult = r.ok ? "LEAK" : "refused",
    () => window.storageResult = "refused");
window.assetResult = "pending";
fetch(new URLSearchParams(location.search).get("asset"), { credentials: "include" })
  .then(r => window.assetResult = r.ok ? "LEAK" : "refused", () => window.assetResult = "refused");
</script>
HTML
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=127.0.0.1 \
    -keyout "$WORK/key.pem" -out "$WORK/cert.pem" 2>/dev/null
python3 -I - "$WORK" >"$WORK/port" <<'PY' &
import functools, http.server, ssl, sys
work = sys.argv[1]
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=work + "/site")
http.server.SimpleHTTPRequestHandler.log_message = lambda *a: None
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(work + "/cert.pem", work + "/key.pem")
server.socket = context.wrap_socket(server.socket, server_side=True)
print(server.server_address[1], flush=True)
server.serve_forever()
PY
SERVER=$!
for _ in $(seq 50); do [[ -s "$WORK/port" ]] && break; sleep 0.1; done

cd "$REPO"
BIN="$(cargo test --locked -p frame-web --lib --no-run 2>&1 | sed -n 's/.*Executable.*(\(.*\))$/\1/p')"
"$SCRIPTS/headless-gnome.sh" start "$NAME" >/dev/null
"$SCRIPTS/headless-gnome.sh" run "$NAME" -- env \
    PULSE_PROP=state.restore-props=false \
    FRAME_WEB_TEST_VIDEO="$VIDEO" FRAME_WEB_TEST_DIR="$WORK/wallpapers" \
    FRAME_WEB_TEST_HTTPS="https://127.0.0.1:$(cat "$WORK/port")/remote.html" \
    "$REPO/${BIN#"$REPO/"}" --ignored --nocapture web_view_against_a_live_compositor
