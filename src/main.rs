#![deny(warnings)]

use std::{collections::HashMap};
use std::sync::atomic::{AtomicU8, Ordering};


use log::LevelFilter;
use std::io::Write;
use chrono::Local;
use env_logger::Builder;
use warp::{Filter, Rejection, Reply};
use ab_glyph::{FontRef, PxScale};
use imageproc::drawing::{draw_text_mut, text_size};

extern crate log;

/// Path to the latest stitched composite snapshot on disk.
const COMPOSITE_LATEST_PATH: &str = "snapshots/composite-latest.png";
/// Embedded TTF used to draw the status overlay. Tuffy is public domain.
const FONT_DATA: &[u8] = include_bytes!("../assets/Tuffy.ttf");

/// Path to the firmware image the device downloads over OTA.
const FIRMWARE_BIN_PATH: &str = "firmware/rust-motor.bin";
/// Path to a text file holding the latest firmware version string.
const FIRMWARE_VERSION_PATH: &str = "firmware/version.txt";
/// Path to the hex-encoded Ed25519 signature of the firmware image.
const FIRMWARE_SIG_PATH: &str = "firmware/rust-motor.sig";

/// Minimal viewer page served at `GET /`: shows the latest snapshot
/// (`/latest.png`) and auto-refreshes it client-side every few seconds.
const INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>rust-motor — latest snapshot</title>
<style>
  :root { color-scheme: dark; }
  html, body { margin: 0; height: 100%; background: #111; color: #ddd;
    font-family: system-ui, -apple-system, sans-serif; }
  body { display: flex; flex-direction: column; align-items: center;
    justify-content: center; gap: 12px; }
  h1 { font-size: 1rem; font-weight: 500; margin: 0; color: #888;
    letter-spacing: .05em; }
  #shot { max-width: 96vw; max-height: 85vh; image-rendering: pixelated;
    border-radius: 6px; box-shadow: 0 4px 24px rgba(0,0,0,.6);
    background: #000; min-width: 240px; min-height: 160px; }
  #status { font-size: .8rem; color: #666; }
  #controls { display: flex; align-items: center; gap: 10px; font-size: .8rem; }
  #controls button { background: #222; color: #ddd; border: 1px solid #444;
    border-radius: 5px; padding: 5px 12px; cursor: pointer; font: inherit; }
  #controls button:hover { background: #2c2c2c; }
  #mode { color: #6ad06a; font-weight: 600; }
  #controls button.active { border-color: #6ad06a; color: #6ad06a; }
</style>
</head>
<body>
  <h1>rust-motor — latest snapshot</h1>
  <img id="shot" alt="latest snapshot">
  <div id="status">loading…</div>
  <div id="controls">
    <span>mode: <span id="mode">…</span></span>
    <button data-mode="normal">normal</button>
    <button data-mode="testmode">test (up/down + snap)</button>
    <button data-mode="motortest">motor test (loop)</button>
  </div>
<script>
  const img = document.getElementById('shot');
  const status = document.getElementById('status');
  const mode = document.getElementById('mode');
  const REFRESH_MS = 3000;
  function reload() {
    const next = new Image();
    next.onload = () => {
      img.src = next.src;
      status.textContent = 'updated ' + new Date().toLocaleTimeString();
    };
    next.onerror = () => { status.textContent = 'waiting for first snapshot…'; };
    next.src = '/latest.png?t=' + Date.now();
  }
  const buttons = [...document.querySelectorAll('#controls button')];
  async function refreshMode() {
    try {
      const m = (await (await fetch('/mode')).text()).trim();
      mode.textContent = m;
      buttons.forEach(b => b.classList.toggle('active', b.dataset.mode === m));
    } catch { mode.textContent = '?'; }
  }
  async function setMode(m) {
    try { await fetch('/mode?set=' + m, { method: 'POST' }); } catch {}
    refreshMode();
  }
  buttons.forEach(b => b.onclick = () => setMode(b.dataset.mode));
  reload();
  refreshMode();
  setInterval(reload, REFRESH_MS);
  setInterval(refreshMode, 5000);
</script>
</body>
</html>
"#;

/// Server-controlled operating mode reported to the device via `GET /actions`.
/// 0 = normal, 1 = testmode (motor up/down + snapshot each wake), 2 = motortest
/// (continuous motor up/down loop). In-memory only, so it resets to "normal" if the
/// backend restarts (the device falls back to normal on its next poll).
static MODE: AtomicU8 = AtomicU8::new(0);

/// Map the stored mode byte to the token the device's `/actions` parser expects.
fn mode_str(m: u8) -> &'static str {
    match m {
        1 => "testmode",
        2 => "motortest",
        _ => "normal",
    }
}

/// Parse a mode token into its byte; unknown tokens fall back to normal (0).
fn mode_from_str(s: &str) -> u8 {
    match s {
        "testmode" => 1,
        "motortest" => 2,
        _ => 0,
    }
}

/// Rejection raised when an upload request fails Basic authentication.
#[derive(Debug)]
struct Unauthorized;
impl warp::reject::Reject for Unauthorized {}

/// Validate an `Authorization: Basic <base64(user:pass)>` header against the
/// `OTA_USER` / `OTA_PASS` environment variables. Fails closed: if either env
/// var is unset/empty, all uploads are rejected.
fn check_basic_auth(header: Option<&str>) -> bool {
    use base64::Engine;

    let expected_user = std::env::var("OTA_USER").unwrap_or_default();
    let expected_pass = std::env::var("OTA_PASS").unwrap_or_default();
    if expected_user.is_empty() || expected_pass.is_empty() {
        log::warn!("Upload rejected: OTA_USER / OTA_PASS not configured");
        return false;
    }

    let Some(value) = header.and_then(|h| h.strip_prefix("Basic ")) else {
        return false;
    };
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(value.trim()) else {
        return false;
    };
    let Ok(creds) = String::from_utf8(decoded) else {
        return false;
    };
    let Some((user, pass)) = creds.split_once(':') else {
        return false;
    };
    user == expected_user && pass == expected_pass
}

/// Filter that requires valid Basic auth, extracting nothing on success.
fn require_auth() -> impl Filter<Extract = (), Error = Rejection> + Clone {
    warp::header::optional::<String>("authorization")
        .and_then(|auth: Option<String>| async move {
            if check_basic_auth(auth.as_deref()) {
                Ok::<(), Rejection>(())
            } else {
                Err(warp::reject::custom(Unauthorized))
            }
        })
        .untuple_one()
}

/// Rejection raised when a device request is missing/has a bad device token.
#[derive(Debug)]
struct DeviceUnauthorized;
impl warp::reject::Reject for DeviceUnauthorized {}

/// Validate the `X-Device-Token` header against the `DEVICE_TOKEN` env var.
/// Fails closed: if `DEVICE_TOKEN` is unset/empty, all device requests are rejected.
fn check_device_token(header: Option<&str>) -> bool {
    let expected = std::env::var("DEVICE_TOKEN").unwrap_or_default();
    if expected.is_empty() {
        log::warn!("Device request rejected: DEVICE_TOKEN not configured");
        return false;
    }
    header == Some(expected.as_str())
}

/// Filter that requires a valid device token, extracting nothing on success.
fn require_device_token() -> impl Filter<Extract = (), Error = Rejection> + Clone {
    warp::header::optional::<String>("x-device-token")
        .and_then(|token: Option<String>| async move {
            if check_device_token(token.as_deref()) {
                Ok::<(), Rejection>(())
            } else {
                Err(warp::reject::custom(DeviceUnauthorized))
            }
        })
        .untuple_one()
}

#[tokio::main]
async fn main() {
    Builder::new()
        .format(|buf, record| {
            writeln!(buf,
                "{} [{}] - {}",
                Local::now().format("%Y-%m-%dT%H:%M:%S"),
                record.level(),
                record.args()
            )
        })
        .filter(None, LevelFilter::Info)
        .init();
    log::info!("Starting process..");

    // Device-facing endpoints all require a valid X-Device-Token header.
    let status_endpoint = warp::path!("status")
        .and(warp::post())
        .and(require_device_token())
        .and(warp::body::json())
        .and_then(handle_post_user);

    let command_endpoint = warp::path!("actions")
        .and(warp::get())
        .and(require_device_token())
        .and_then(handle_queued_actions);

    let firmware_version_endpoint = warp::path!("firmware" / "version")
        .and(warp::get())
        .and(require_device_token())
        .and_then(handle_firmware_version);

    let firmware_bin_endpoint = warp::path!("firmware" / "bin")
        .and(warp::get())
        .and(require_device_token())
        .and_then(handle_firmware_bin);

    let firmware_signature_endpoint = warp::path!("firmware" / "signature")
        .and(warp::get())
        .and(require_device_token())
        .and_then(handle_firmware_signature);

    // Upload a new image: POST /firmware/upload?version=X.Y.Z with the raw .bin
    // as the request body. Stores it and updates the advertised version.
    let firmware_upload_endpoint = warp::path!("firmware" / "upload")
        .and(warp::post())
        .and(require_auth())
        .and(warp::query::<HashMap<String, String>>())
        .and(warp::body::content_length_limit(8 * 1024 * 1024))
        .and(warp::body::bytes())
        .and_then(handle_firmware_upload);

    // Camera snapshot from the device: POST /snapshot?w=160&h=120 with raw
    // RGB565 pixel data as the body. Saved + converted to PNG under snapshots/.
    let snapshot_endpoint = warp::path!("snapshot")
        .and(warp::post())
        .and(require_device_token())
        .and(warp::query::<HashMap<String, String>>())
        .and(warp::body::content_length_limit(4 * 1024 * 1024))
        .and(warp::body::bytes())
        .and_then(handle_snapshot);

    // User-facing: the latest snapshot with the current status overlaid as text.
    let latest_png_endpoint = warp::path!("latest.png")
        .and(warp::get())
        .and_then(handle_latest_png);

    // User-facing: a minimal HTML page at / that shows latest.png and refreshes it.
    let index_endpoint = warp::path::end()
        .and(warp::get())
        .and_then(handle_index);

    // User-facing: set/read the device mode (POST ?set=normal|testmode|motortest / GET).
    let set_mode_endpoint = warp::path!("mode")
        .and(warp::post())
        .and(warp::query::<HashMap<String, String>>())
        .and_then(handle_set_mode);
    let get_mode_endpoint = warp::path!("mode")
        .and(warp::get())
        .and_then(handle_get_mode);

    let cors = warp::cors()
        .allow_any_origin()
        .allow_methods(vec!["GET", "POST", "PUT", "DELETE", "OPTIONS"])
        .allow_headers(vec!["Content-Type", "Access-Control-Allow-Origin", "X-Device-Token"]);

    let options = warp::options().map(warp::reply);

    let routes = status_endpoint
        .or(command_endpoint)
        .or(firmware_version_endpoint)
        .or(firmware_bin_endpoint)
        .or(firmware_signature_endpoint)
        .or(firmware_upload_endpoint)
        .or(snapshot_endpoint)
        .or(latest_png_endpoint)
        .or(index_endpoint)
        .or(set_mode_endpoint)
        .or(get_mode_endpoint)
        .or(options)
        .with(cors)
        .recover(handle_rejection);

    log::info!("Serving on 3030.");
    warp::serve(routes).run(([0, 0, 0, 0], 3030)).await;
}

async fn handle_rejection(err: Rejection) -> Result<impl Reply, Rejection> {
    if err.find::<Unauthorized>().is_some() {
        let response = warp::http::Response::builder()
            .status(warp::http::StatusCode::UNAUTHORIZED)
            .header("WWW-Authenticate", "Basic realm=\"rust-motor-ota\"")
            .header("Access-Control-Allow-Origin", "*")
            .body("Unauthorized")
            .unwrap();
        Ok(response)
    } else if err.find::<DeviceUnauthorized>().is_some() {
        let response = warp::http::Response::builder()
            .status(warp::http::StatusCode::UNAUTHORIZED)
            .header("Access-Control-Allow-Origin", "*")
            .body("Invalid or missing device token")
            .unwrap();
        Ok(response)
    } else if err.is_not_found() {
        let response = warp::http::Response::builder()
            .status(warp::http::StatusCode::NOT_FOUND)
            .header("Access-Control-Allow-Origin", "*") // ✅ Add CORS header
            .body("Not Found")
            .unwrap();
        Ok(response)
    } else {
        let response = warp::http::Response::builder()
            .status(warp::http::StatusCode::BAD_REQUEST)
            .header("Access-Control-Allow-Origin", "*") // ✅ Add CORS header
            .body("Something went wrong")
            .unwrap();
        Ok(response)
    }
}

async fn handle_queued_actions() -> Result<impl Reply, Rejection> {
    // Report the current mode token to the device, which acts on it each wake.
    let body = mode_str(MODE.load(Ordering::Relaxed));
    Ok(plain_response(warp::http::StatusCode::OK, body.to_string()))
}

/// Set the device mode: `POST /mode?set=normal|testmode|motortest`. Open (no auth)
/// so the viewer page's buttons can hit it on the LAN.
async fn handle_set_mode(query: HashMap<String, String>) -> Result<impl Reply, Rejection> {
    let m = mode_from_str(query.get("set").map(|s| s.as_str()).unwrap_or("normal"));
    MODE.store(m, Ordering::Relaxed);
    log::info!("Mode set to {}", mode_str(m));
    Ok(plain_response(warp::http::StatusCode::OK, mode_str(m).to_string()))
}

/// Report the current mode as plain text for the page.
async fn handle_get_mode() -> Result<impl Reply, Rejection> {
    let body = mode_str(MODE.load(Ordering::Relaxed));
    Ok(plain_response(warp::http::StatusCode::OK, body.to_string()))
}

/// Most recent telemetry map received on `POST /status`, shared so the overlay
/// renderer can stamp it onto the latest snapshot. Mirrors the `COMPOSITE` pattern.
static LATEST_STATUS: std::sync::LazyLock<std::sync::Mutex<Option<HashMap<String, String>>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

async fn handle_post_user(body: HashMap<String, String>) -> Result<impl Reply, Rejection> {
    log::info!("Status update: {:#?}", body);
    *LATEST_STATUS.lock().unwrap() = Some(body);
    write_latest_overlay();
    Ok(warp::reply::with_status("", warp::http::StatusCode::OK))
}

/// Render the overlay (latest composite + latest status) and bake it into
/// snapshots/latest-overlay.png, so it can be opened as a plain file — the same
/// image GET /latest.png renders on the fly. Best-effort.
fn write_latest_overlay() {
    if let Some(png) = render_latest_overlay() {
        if let Err(e) = std::fs::write("snapshots/latest-overlay.png", png) {
            log::warn!("Could not write latest-overlay.png: {}", e);
        }
    }
}

/// Rough state-of-charge (%) from pack millivolts for 3x NiMH. NiMH has a flat
/// discharge curve (and the reading is taken under load), so this is only a
/// coarse estimate — piecewise-linear over approximate anchor points.
fn battery_percent(mv: u32) -> u32 {
    const CURVE: &[(u32, u32)] = &[
        (3100, 0),
        (3300, 10),
        (3400, 20),
        (3500, 30),
        (3600, 45),
        (3700, 60),
        (3850, 75),
        (4000, 90),
        (4200, 100),
    ];
    if mv <= CURVE[0].0 {
        return 0;
    }
    for w in CURVE.windows(2) {
        let (lo_mv, lo_p) = w[0];
        let (hi_mv, hi_p) = w[1];
        if mv <= hi_mv {
            return lo_p + (mv - lo_mv) * (hi_p - lo_p) / (hi_mv - lo_mv);
        }
    }
    100
}

/// Human-readable lines summarising the latest status map, in display order.
/// Only includes fields that are actually present.
fn status_lines(status: Option<&HashMap<String, String>>) -> Vec<String> {
    let Some(s) = status else {
        return vec!["no status received yet".to_string()];
    };
    let mut lines = Vec::new();
    if let Some(v) = s.get("position") {
        lines.push(format!("pos:  {}", v));
    }
    if let Some(v) = s.get("battery_mv") {
        let low = s
            .get("battery_low")
            .map(|b| b.eq_ignore_ascii_case("true") || b == "1")
            .unwrap_or(false);
        let pct = v
            .parse::<u32>()
            .ok()
            .map(|mv| format!(" ~{}%", battery_percent(mv)))
            .unwrap_or_default();
        lines.push(format!("batt: {} mV{}{}", v, pct, if low { "  LOW" } else { "" }));
    }
    if let Some(v) = s.get("temp_c") {
        lines.push(format!("temp: {} C", v));
    }
    if let Some(v) = s.get("humidity_pct") {
        lines.push(format!("hum:  {} %", v));
    }
    if let Some(v) = s.get("time") {
        lines.push(format!("time: {}", v));
    }
    if lines.is_empty() {
        lines.push("status: (no displayable fields)".to_string());
    }
    lines
}

/// Darken a rectangle in-place by blending toward black, giving the overlay text
/// a legible semi-transparent backdrop. Coordinates are clamped to the image.
fn darken_rect(img: &mut image::RgbImage, x: i32, y: i32, w: i32, h: i32, alpha: f32) {
    let iw = img.width() as i32;
    let ih = img.height() as i32;
    for yy in y.max(0)..(y + h).min(ih) {
        for xx in x.max(0)..(x + w).min(iw) {
            let p = img.get_pixel_mut(xx as u32, yy as u32);
            for c in 0..3 {
                p[c] = (p[c] as f32 * (1.0 - alpha)) as u8;
            }
        }
    }
}

/// Load the latest composite, draw the current status as a few lines of text over
/// a dark box in the top-left corner, and return the result encoded as PNG bytes.
/// Returns `None` if no composite exists yet.
fn render_latest_overlay() -> Option<Vec<u8>> {
    let mut img = image::open(COMPOSITE_LATEST_PATH).ok()?.to_rgb8();

    let lines = {
        let guard = LATEST_STATUS.lock().unwrap();
        status_lines(guard.as_ref())
    };

    let font = FontRef::try_from_slice(FONT_DATA).expect("embedded font is valid");
    let scale_px = (img.height() as f32 * 0.06).clamp(13.0, 36.0);
    let scale = PxScale::from(scale_px);
    let pad = 6i32;
    let gap = (scale_px * 0.30) as i32;

    let mut text_w = 0i32;
    let mut line_h = 0i32;
    for line in &lines {
        let (w, lh) = text_size(scale, &font, line);
        text_w = text_w.max(w as i32);
        line_h = line_h.max(lh as i32);
    }
    let n = lines.len() as i32;
    let box_w = text_w + pad * 2;
    let box_h = n * line_h + (n - 1).max(0) * gap + pad * 2;

    let ox = 4i32;
    let oy = 4i32;
    darken_rect(&mut img, ox, oy, box_w, box_h, 0.55);

    let mut y = oy + pad;
    for line in &lines {
        draw_text_mut(&mut img, image::Rgb([255, 255, 255]), ox + pad, y, scale, &font, line);
        y += line_h + gap;
    }

    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).ok()?;
    Some(buf.into_inner())
}

/// Serve the minimal viewer page that displays and auto-refreshes latest.png.
async fn handle_index() -> Result<impl Reply, Rejection> {
    let response = warp::http::Response::builder()
        .status(warp::http::StatusCode::OK)
        .header("Content-Type", "text/html; charset=utf-8")
        .header("Access-Control-Allow-Origin", "*")
        .body(INDEX_HTML)
        .unwrap();
    Ok(response)
}

/// Render the latest snapshot with the status overlay and serve it as a PNG.
/// 404s when no composite snapshot has been produced yet.
async fn handle_latest_png() -> Result<impl Reply, Rejection> {
    match render_latest_overlay() {
        Some(bytes) => {
            log::info!("Serving latest.png overlay ({} bytes)", bytes.len());
            let response = warp::http::Response::builder()
                .status(warp::http::StatusCode::OK)
                .header("Content-Type", "image/png")
                .header("Access-Control-Allow-Origin", "*")
                .body(bytes)
                .unwrap();
            Ok(response)
        }
        None => {
            let response = warp::http::Response::builder()
                .status(warp::http::StatusCode::NOT_FOUND)
                .header("Access-Control-Allow-Origin", "*")
                .body(b"no composite snapshot available yet".to_vec())
                .unwrap();
            Ok(response)
        }
    }
}

/// Latest firmware version the device should be running, read fresh each request
/// from `firmware/version.txt` so it can be updated without restarting.
async fn handle_firmware_version() -> Result<impl Reply, Rejection> {
    let version = std::fs::read_to_string(FIRMWARE_VERSION_PATH)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "0.0.0".to_string());
    log::info!("Serving firmware version: {}", version);
    let response = warp::http::Response::builder()
        .status(warp::http::StatusCode::OK)
        .header("Content-Type", "text/plain")
        .header("Access-Control-Allow-Origin", "*")
        .body(version)
        .unwrap();
    Ok(response)
}

/// Store an uploaded firmware image and bump the advertised version.
/// `POST /firmware/upload?version=X.Y.Z` with the raw `.bin` as the body.
async fn handle_firmware_upload(
    query: HashMap<String, String>,
    body: bytes::Bytes,
) -> Result<impl Reply, Rejection> {
    let version = match query.get("version").map(|v| v.trim()) {
        Some(v) if !v.is_empty() => v.to_string(),
        _ => return Ok(plain_response(
            warp::http::StatusCode::BAD_REQUEST,
            "missing or empty ?version= query parameter".to_string(),
        )),
    };

    // A 64-byte Ed25519 signature, hex-encoded (128 chars). We don't hold the
    // signing key here (offline signing); we just validate the shape and store.
    let signature = match query.get("signature").map(|s| s.trim()) {
        Some(s) if s.len() == 128 && hex::decode(s).is_ok() => s.to_lowercase(),
        _ => return Ok(plain_response(
            warp::http::StatusCode::BAD_REQUEST,
            "missing or malformed ?signature= (expected 128 hex chars)".to_string(),
        )),
    };

    if let Err(e) = std::fs::create_dir_all("firmware") {
        log::error!("Could not create firmware dir: {}", e);
        return Ok(plain_response(
            warp::http::StatusCode::INTERNAL_SERVER_ERROR,
            "could not create firmware dir".to_string(),
        ));
    }
    if let Err(e) = std::fs::write(FIRMWARE_BIN_PATH, &body) {
        log::error!("Could not write firmware image: {}", e);
        return Ok(plain_response(
            warp::http::StatusCode::INTERNAL_SERVER_ERROR,
            "could not write firmware image".to_string(),
        ));
    }
    if let Err(e) = std::fs::write(FIRMWARE_SIG_PATH, &signature) {
        log::error!("Could not write signature file: {}", e);
        return Ok(plain_response(
            warp::http::StatusCode::INTERNAL_SERVER_ERROR,
            "could not write signature file".to_string(),
        ));
    }
    if let Err(e) = std::fs::write(FIRMWARE_VERSION_PATH, format!("{}\n", version)) {
        log::error!("Could not write version file: {}", e);
        return Ok(plain_response(
            warp::http::StatusCode::INTERNAL_SERVER_ERROR,
            "could not write version file".to_string(),
        ));
    }

    log::info!("Stored firmware {} ({} bytes) + signature", version, body.len());
    Ok(plain_response(
        warp::http::StatusCode::OK,
        format!("stored firmware {} ({} bytes)", version, body.len()),
    ))
}

/// Receive a raw RGB565 camera frame and save it as both raw bytes and a PNG
/// under snapshots/. Body length must be w*h*2. Timestamps the filenames.
async fn handle_snapshot(
    query: HashMap<String, String>,
    body: bytes::Bytes,
) -> Result<impl Reply, Rejection> {
    let w: u32 = query.get("w").and_then(|s| s.parse().ok()).unwrap_or(0);
    let h: u32 = query.get("h").and_then(|s| s.parse().ok()).unwrap_or(0);
    let expected = w as usize * h as usize * 2;
    if w == 0 || h == 0 || body.len() != expected {
        return Ok(plain_response(
            warp::http::StatusCode::BAD_REQUEST,
            format!("expected w*h*2 bytes (w={} h={} -> {}), got {}", w, h, expected, body.len()),
        ));
    }

    if let Err(e) = std::fs::create_dir_all("snapshots") {
        log::error!("Could not create snapshots dir: {}", e);
        return Ok(plain_response(
            warp::http::StatusCode::INTERNAL_SERVER_ERROR,
            "could not create snapshots dir".to_string(),
        ));
    }

    let ts = Local::now().format("%Y%m%d-%H%M%S%.3f").to_string();
    // Keep the raw bytes too — handy for debugging byte order / color issues.
    let _ = std::fs::write(format!("snapshots/{}.rgb565", ts), &body);

    let img = decode_rgb565_decomb(&body, w, h);

    // Optional tiling: the device can split a higher-resolution frame into a
    // gx*gy grid of (w*h) tiles and upload each with its qx,qy index; we stitch
    // them into one composite server-side. gx/gy default to 1 (a plain full frame).
    let gx: u32 = query.get("gx").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let gy: u32 = query.get("gy").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let qx: u32 = query.get("qx").and_then(|s| s.parse().ok()).unwrap_or(0);
    let qy: u32 = query.get("qy").and_then(|s| s.parse().ok()).unwrap_or(0);
    // Frame index / count when the device sends several frames per tile to be
    // averaged (noise reduction). Default f=0, nf=1 (a single frame).
    let f: u32 = query.get("f").and_then(|s| s.parse().ok()).unwrap_or(0);
    let nf: u32 = query.get("nf").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);

    // Always save the individual tile/frame PNG (handy for debugging).
    if let Err(e) = img.save(format!("snapshots/{}.png", ts)) {
        log::error!("Could not save PNG: {}", e);
        return Ok(plain_response(
            warp::http::StatusCode::INTERNAL_SERVER_ERROR,
            "could not save png".to_string(),
        ));
    }

    if gx <= 1 && gy <= 1 {
        log::info!("Saved snapshot {}.png ({}x{})", ts, w, h);
        return Ok(plain_response(
            warp::http::StatusCode::OK,
            format!("saved {}.png ({}x{})", ts, w, h),
        ));
    }

    // Tiled mode: average this frame into the tile's slot of the composite canvas.
    let Some(composite) = place_tile(&img, gx, gy, qx, qy, w, h, f) else {
        return Ok(plain_response(
            warp::http::StatusCode::OK,
            format!("saved tile {}.png but qx={} qy={} out of {}x{} grid", ts, qx, qy, gx, gy),
        ));
    };
    // Save the (possibly partial) composite live; the final frame of the final
    // tile also gets a timestamped copy.
    let _ = composite.save(COMPOSITE_LATEST_PATH);
    let last = qx + 1 == gx && qy + 1 == gy && f + 1 == nf;
    if last {
        let _ = composite.save(format!("snapshots/{}-composite.png", ts));
        log::info!("Saved composite {}-composite.png ({}x{})", ts, gx * w, gy * h);
        // Refresh the baked overlay so latest-overlay.png shows the new photo.
        write_latest_overlay();
    }
    Ok(plain_response(
        warp::http::StatusCode::OK,
        format!(
            "tile qx={} qy={} f={}/{} placed{}",
            qx, qy, f, nf,
            if last { " — composite complete" } else { "" }
        ),
    ))
}

/// RGB565 -> RGB888 with per-line byte-swap auto-correction. The OV7670 outputs
/// big-endian RGB565, but the ESP32 I2S capture slips the 16-bit byte framing by
/// one byte each line (PCLK keeps toggling through HBLANK), so every *other* line
/// comes out byte-swapped — "a different colour on every second line". Which
/// parity is swapped can differ frame to frame, so we decode big-endian, and also
/// with the even and odd rows swapped, and keep whichever has the smoothest
/// line-to-line colour (the wrong phase leaves a strong vertical comb).
fn decode_rgb565_decomb(body: &[u8], w: u32, h: u32) -> image::RgbImage {
    // mode -1 = no swap, 0 = swap even rows, 1 = swap odd rows
    let decode = |mode: i32| -> image::RgbImage {
        let mut img = image::RgbImage::new(w, h);
        for y in 0..h {
            let swap = mode >= 0 && (y % 2) as i32 == mode;
            for x in 0..w {
                let i = ((y * w + x) * 2) as usize;
                let px = if swap {
                    u16::from_le_bytes([body[i], body[i + 1]])
                } else {
                    u16::from_be_bytes([body[i], body[i + 1]])
                };
                let r5 = (px >> 11) & 0x1f;
                let g6 = (px >> 5) & 0x3f;
                let b5 = px & 0x1f;
                let r = ((r5 << 3) | (r5 >> 2)) as u8;
                let g = ((g6 << 2) | (g6 >> 4)) as u8;
                let b = ((b5 << 3) | (b5 >> 2)) as u8;
                img.put_pixel(x, y, image::Rgb([r, g, b]));
            }
        }
        img
    };
    // Roughness = total squared colour difference between vertically adjacent
    // pixels; the correct decode minimises it (the comb is high-frequency vertical).
    let roughness = |img: &image::RgbImage| -> u64 {
        let mut sum = 0u64;
        for y in 1..h {
            for x in 0..w {
                let a = img.get_pixel(x, y).0;
                let b = img.get_pixel(x, y - 1).0;
                for c in 0..3 {
                    let d = a[c] as i64 - b[c] as i64;
                    sum += (d * d) as u64;
                }
            }
        }
        sum
    };
    [-1, 0, 1]
        .into_iter()
        .map(decode)
        .min_by_key(roughness)
        .unwrap()
}

/// Shared stitch canvas for tiled captures.
struct Composite {
    gx: u32,
    gy: u32,
    tile_w: u32,
    tile_h: u32,
    img: image::RgbImage,
}
static COMPOSITE: std::sync::LazyLock<std::sync::Mutex<Option<Composite>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

/// Average a tile frame into its slot of the shared composite canvas, returning
/// the current canvas. `f` is the frame index within the tile: f=0 writes the
/// slot, f>0 running-averages into it (slot = (slot*f + frame) / (f+1)). A fresh
/// canvas is started when the very first frame (qx=qy=0, f=0) of a new sweep
/// arrives or the grid/tile size changes.
fn place_tile(
    tile: &image::RgbImage,
    gx: u32,
    gy: u32,
    qx: u32,
    qy: u32,
    w: u32,
    h: u32,
    f: u32,
) -> Option<image::RgbImage> {
    if qx >= gx || qy >= gy {
        return None;
    }
    let mut guard = COMPOSITE.lock().unwrap();
    let needs_new = match guard.as_ref() {
        Some(c) => {
            c.gx != gx
                || c.gy != gy
                || c.tile_w != w
                || c.tile_h != h
                || (qx == 0 && qy == 0 && f == 0)
        }
        None => true,
    };
    if needs_new {
        *guard = Some(Composite {
            gx,
            gy,
            tile_w: w,
            tile_h: h,
            img: image::RgbImage::new(gx * w, gy * h),
        });
    }
    let c = guard.as_mut().unwrap();
    for ty in 0..h {
        for tx in 0..w {
            let p = tile.get_pixel(tx, ty).0;
            let x = qx * w + tx;
            let y = qy * h + ty;
            let out = if f == 0 {
                p
            } else {
                let old = c.img.get_pixel(x, y).0;
                [
                    ((old[0] as u32 * f + p[0] as u32) / (f + 1)) as u8,
                    ((old[1] as u32 * f + p[1] as u32) / (f + 1)) as u8,
                    ((old[2] as u32 * f + p[2] as u32) / (f + 1)) as u8,
                ]
            };
            c.img.put_pixel(x, y, image::Rgb(out));
        }
    }
    Some(c.img.clone())
}

/// Serve the hex-encoded Ed25519 signature of the current firmware image.
async fn handle_firmware_signature() -> Result<impl Reply, Rejection> {
    match std::fs::read_to_string(FIRMWARE_SIG_PATH) {
        Ok(sig) => Ok(plain_response(warp::http::StatusCode::OK, sig.trim().to_string())),
        Err(e) => {
            log::warn!("Signature not available at {}: {}", FIRMWARE_SIG_PATH, e);
            Ok(plain_response(
                warp::http::StatusCode::NOT_FOUND,
                "signature not found".to_string(),
            ))
        }
    }
}

/// Build a plain-text response with the CORS header the device/clients expect.
fn plain_response(status: warp::http::StatusCode, body: String) -> warp::http::Response<String> {
    warp::http::Response::builder()
        .status(status)
        .header("Content-Type", "text/plain")
        .header("Access-Control-Allow-Origin", "*")
        .body(body)
        .unwrap()
}

/// Serve the raw firmware image for the device to stream into its OTA slot.
async fn handle_firmware_bin() -> Result<impl Reply, Rejection> {
    match std::fs::read(FIRMWARE_BIN_PATH) {
        Ok(bytes) => {
            log::info!("Serving firmware image ({} bytes)", bytes.len());
            let response = warp::http::Response::builder()
                .status(warp::http::StatusCode::OK)
                .header("Content-Type", "application/octet-stream")
                .header("Access-Control-Allow-Origin", "*")
                .body(bytes)
                .unwrap();
            Ok(response)
        }
        Err(e) => {
            log::warn!("Firmware image not available at {}: {}", FIRMWARE_BIN_PATH, e);
            let response = warp::http::Response::builder()
                .status(warp::http::StatusCode::NOT_FOUND)
                .header("Access-Control-Allow-Origin", "*")
                .body(b"firmware not found".to_vec())
                .unwrap();
            Ok(response)
        }
    }
}