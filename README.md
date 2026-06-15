# rust-motor-backend

Companion server for the [`rust-motor`](../rust-motor) ESP32 coop controller — a
small `warp`/`tokio` HTTP service. It takes the device's telemetry and camera
tiles, serves signed OTA updates, and produces a single annotated snapshot image.

Runs on a Synology NAS as a static musl binary (see the [`justfile`](justfile)),
or locally for development.

## Endpoints

| Method / path | Auth | Purpose |
|---|---|---|
| `POST /status` | device token | receive device status (position, battery, temp, humidity, time) |
| `GET /actions` | device token | return a queued manual command (`up`/`down`) for the device |
| `POST /snapshot` | device token | receive a camera tile; de-comb + stitch into the composite |
| `GET /latest.png` | — | composite image with the latest status drawn on it |
| `GET /firmware/version` | device token | advertised OTA version |
| `GET /firmware/bin` / `signature` | device token | OTA image + Ed25519 signature |
| `POST /firmware/upload` | basic auth | upload a new signed firmware image |

## Camera stitching

The device sends the photo as a grid of `w×h` tiles (`?gx=&gy=&qx=&qy=`), each
RGB565. The server:

1. **De-combs** each tile — the ESP32's I²S capture byte-swaps every other line;
   it auto-detects the phase and corrects it.
2. **Averages** multiple frames per tile (`?f=&nf=`) to cut low-light noise.
3. **Stitches** the tiles into `snapshots/composite-latest.png` (+ a timestamped
   archive when a sweep completes).
4. **Overlays** the latest status (position, battery mV + estimated %, temp,
   humidity, time) onto `snapshots/latest-overlay.png` and `GET /latest.png`.

Snapshots are also saved as raw `.rgb565`; `src/bin/rgb565.rs` renders them to
PNG in several byte/channel orders for debugging.

## Run / deploy

```sh
just run        # build (host target) + run on 0.0.0.0:3030, loading .env
just deploy     # build static musl binary, scp to the NAS
just install    # swap the binary + restart the systemd service on the NAS
just keygen     # generate the Ed25519 OTA signing keypair
```

### Config (`.env`)

| Var | Meaning |
|---|---|
| `DEVICE_TOKEN` | must match the device's `device_token` |
| `OTA_USER` / `OTA_PASS` | basic-auth credentials for firmware upload |

All auth fails closed: if a variable is unset, the corresponding requests are
rejected.
