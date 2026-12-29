# Setup guide

`post` runs as two local binaries: `postd` (background sync, SQLite FTS5 store, and Blitz HTML renderer on `127.0.0.1:4729`) and `post` (native Rune GPU desktop app).

## 1. Install

### Prebuilt Linux release (x86_64)

Download `post-linux-x86_64.tar.gz` from the [Releases](https://github.com/Tetraslam/post/releases) page, extract it, and put `postd` and `post` on your `PATH`:

```sh
tar xzf post-linux-x86_64.tar.gz
install -Dm755 postd post ~/.local/bin/
```

### Build from source

Requires a current Rust toolchain (edition 2024) and a Wayland or X11 desktop with Vulkan/OpenGL support. SQLite and TLS (`rustls`) are bundled — no extra system libraries are needed on standard Linux desktops.

```sh
git clone https://github.com/Tetraslam/post.git
cd post
./build.sh
```

`./build.sh` compiles both crates in release mode and links `postd` and `post` into `~/.local/bin`.

## 2. Try it offline first

```sh
postd serve --demo &
post
```

`--demo` seeds sample multi-account mail only when no accounts exist yet.

## 3. Connect accounts

All OAuth2 tokens stay on your machine in `~/.config/post/tokens/` (mode `600`). You can authenticate from the terminal below or from **Settings → Accounts** (`,`) inside `post`.

### Gmail & Google Workspace SSO

Google requires your own Desktop OAuth client credentials file at `~/.config/post/google-client.json`:

1. Open [Google Cloud Console](https://console.cloud.google.com/) and create (or select) a project.
2. Enable **Gmail API** (required) and **People API** (optional, for contact autocomplete).
3. Under **APIs & Services → OAuth consent screen**, set User Type to **External** (or Internal for Workspace) and add your Gmail address(es) under **Test users**.
4. Under **APIs & Services → Credentials → Create Credentials → OAuth client ID**, choose **Desktop app**, download the JSON, and save it:

```sh
mkdir -p ~/.config/post
cp ~/Downloads/client_secret_*.json ~/.config/post/google-client.json
chmod 600 ~/.config/post/google-client.json
```

5. Sign in (repeat once per Gmail / Workspace account):

```sh
postd auth-gmail --label Personal
```

### Microsoft 365 (Outlook / university / work)

Microsoft 365 uses device-code OAuth2 — no custom Azure app registration or client secret is needed.

- **Microsoft Graph** (preferred when your tenant allows Graph mail scopes):
  ```sh
  postd auth-m365-graph --label Work
  ```
- **Office 365 IMAP + SMTP XOAUTH2** (for tenants that restrict Graph API but allow Thunderbird/IMAP):
  ```sh
  postd auth-m365-imap --label University
  ```

Follow the printed code and URL in your browser to finish signing in.

### Check configured accounts & backfill

```sh
postd accounts            # list connected accounts and sync state
postd sync                # one-shot sync
postd backfill --limit 250  # pull deeper Inbox, Sent, and Archive history
```

## 4. Run `postd` in the background (systemd)

On Linux with systemd, create `~/.config/systemd/user/postd.service`:

```ini
[Unit]
Description=post local mail sync and render daemon
After=network-online.target

[Service]
ExecStart=%h/.local/bin/postd serve
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
```

Enable and start it:

```sh
systemctl --user daemon-reload
systemctl --user enable --now postd.service
```

Without systemd, launching `post` via `post-launch` starts `postd` automatically if `127.0.0.1:4729` is not already listening.

## 5. Optional: "Needs you" triage (`decider.json`)

`post` can score the newest message of each recent inbox thread using OpenRouter's decisions endpoint (`~perplexity/pplx-decider-flash-latest`) to populate the **Needs you** (`g n`) mailbox while filtering out receipts, broadcasts, and cold sales pitches. The model only writes scores to SQLite — it never moves, archives, deletes, or sends mail.

Create `~/.config/post/decider.json`:

```sh
printf '{"key":"sk-or-your-openrouter-key"}\n' > ~/.config/post/decider.json
chmod 600 ~/.config/post/decider.json
```

Restart `postd` to enable it. Delete the file (or set `"enabled": false`) to turn it off and hide the rail entry.

## 6. Local paths

| path | contents |
| --- | --- |
| `~/.local/share/post/mail.db` | SQLite WAL + FTS5 local mail store |
| `~/.config/post/tokens/` | Per-account OAuth2 access & refresh tokens |
| `~/.config/post/prefs.json` | Theme, density, signatures, notifications, key remaps |
| `~/.config/post/google-client.json` | Google Desktop OAuth client for `auth-gmail` |
| `~/.config/post/decider.json` | Optional OpenRouter key for `Needs you` |
