# Pairing a light (first run)

Lumen talks to the bulb directly over your LAN. Tuya devices broadcast their
ID, IP and protocol version, but **never their local key** — the key is the
AES secret, issued by Tuya's cloud when the device was paired to the phone app.
So pairing is one unavoidable step: fetch that key once, hand it to Lumen, and
never touch the cloud again.

This is the long-form version of the guide in `README.md`. It is also the flow
the app's own pairing screen implements; the commands below are the CLI
equivalent.

---

## Before you start

- The light is already set up in the **Smart Life** (or **Tuya Smart**) app.
- Your Mac is on the same Wi-Fi as the light — same subnet, no guest network or
  AP isolation.
- `lumen` is installed (`/opt/homebrew/bin/lumen` or
  `/Applications/Lumen.app/Contents/MacOS/lumen`).

Check that the light is visible at all:

```bash
lumen scan
```

You should see a line with its id, IP and firmware version. If the scan is
empty, the network is the problem; the key will not help.

---

## Step 1 — Get the local key

Pick whichever route is available to you. All three end with a 16-character
key.

### Option A — Tuya IoT project + tinytuya wizard (recommended)

This is the route that also produces `devices.json`, which contains the key,
the IP and the DP mapping in one file.

1. Sign up at <https://iot.tuya.com>.
2. **Cloud → Development → Create Cloud Project**. Choose the **data center**
   that matches the region your phone app account was registered in — India
   `in`, Europe `eu`, US `us`, Singapore `sg`, China `cn`.
   - If other data centers are greyed out, the free IoT Core trial is holding
     the China slot. Click the **×** next to China, then pick your region.
3. In the project, open **Service API** and authorize **IoT Core** and
   **Authorization Token Management**. Without both, every API call returns
   "permission deny".
4. **Devices → Link App Account → Add App Account**, choose *Automatic*, then
   scan the QR code with **Smart Life → Me → scan icon → Confirm login**.
   Your light should appear under **All Devices**; note its **Device ID**.
5. From **Overview → Authorization Key**, copy the **Access ID** and
   **Access Secret**.
6. Run the wizard:

   ```bash
   python3 -m tinytuya wizard
   ```

   | Prompt | Value |
   |---|---|
   | API Key | Access ID / Client ID |
   | API Secret | Access Secret / Client Secret |
   | Device ID | the light's Device ID |
   | Region | the data center you chose (`in`, `eu`, `us`, `sg`, `cn`) |

   It writes `devices.json` in the current folder. The `key` field for your
   device is the local key.

### Option B — API Explorer (no Python)

In the Tuya portal: **Cloud → API Explorer → Device Management → Get device
information** (not "Get *the* device information" — that one omits the key).
Paste the Device ID, submit, and copy `local_key` from the response.

### Option C — the device details page

**Cloud → Devices →** click the light **→ Local Key**. Some accounts hide the
field; if it is blank, use Option A or B.

---

## Step 2 — Give the key to Lumen

```bash
lumen pair
```

The command scans the LAN, shows every light it finds, and asks for the key:

```
Scanning for Tuya devices (8s)…
Found:
  a1b2c3d4e5f67890123456 at 192.168.0.106 (v3.5)

Using a1b2c3d4e5f67890123456

Paste the local key for this device (16 chars).
Local key: █
```

It verifies the key against the device **before** saving. A wrong key is
reported in place and nothing is written. A correct one produces:

```
Key works. Device reports: {"20": true, "21": "white", ...}
Paired and saved to ~/.lumen/config.json
```

That file is `chmod 600` and holds every paired device. Treat it like a
password.

Confirm without the app:

```bash
lumen status
{"on":true,"mode":"white","brightness":40,"temp":80,"hue":0.0,"rgb":[255,0,0]}
```

Then launch the menu bar app:

```bash
open /Applications/Lumen.app
```

The menu bar icon is filled when the light is on, hollow when off, dotted when
the light is unreachable.

---

## If it goes wrong

| Symptom | Cause / fix |
|---|---|
| `No devices found` | Light is off, on another subnet, or the network isolates clients. `lumen scan` first. |
| `That key did not work` | The key is stale or belongs to another device. Re-copy it; re-pairing the light in the phone app rotates it. |
| `a local key is exactly 16 characters` | You pasted the Device ID or an Access Secret instead of the local key. |
| Key worked, then stopped | Tuya rotated it (firmware update or re-pair in the phone app). Run `lumen pair` again. |
| IP changed | Lumen re-discovers the device by ID; no action needed. |
| Data centers greyed out | Free trial allows one. Free the China slot, then choose your region. |
| "permission deny" in the wizard | **IoT Core** and/or **Authorization Token Management** not authorized, or the trial expired. |

---

## What the key actually is

- 16 ASCII characters, used as an AES-128 key.
- Protocol 3.4 uses AES-CBC with it. Protocol 3.5 does a session-key handshake:
  the permanent key encrypts the negotiated session key, and every command
  after that uses the session key.
- It is per device: two bulbs of the same model have different keys.
- It only works on the LAN. It is not a cloud credential — but publishing it
  lets anyone on your network control the light.

The repo ignores `devices.json`, `tuya-raw.json` and `snapshot.json` for exactly
this reason. Never commit them.

---

## Security checklist

- [ ] `~/.lumen/config.json` is `chmod 600`.
- [ ] `devices.json` and `tuya-raw.json` are untracked (`git status` shows
      nothing).
- [ ] The Tuya **Access Secret** is not in a shell history file you share or a
      committed `.env`.
- [ ] You have run `lumen status` successfully at least once before opening the
      app, so the app is not the first thing to discover a bad key.

---

## References

- [Apply for Tuya Cloud API access](https://developer.tuya.com/en/docs/developer/apply-cloud-api-key?id=Kff30z8sv62ah)
- [tinytuya on PyPI](https://pypi.org/project/tinytuya/)
- [Get local keys (homebridge-tuya-local-platform)](https://nubisco.github.io/homebridge-tuya-local-platform/get-local-keys)
- [Tuya support: Smart Life devices and the local key](https://support.tuya.com/en/help/_detail/Kf9vpx3t5qgpl)
