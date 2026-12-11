# Deploying `gottwoapples-master` on a Fresh Ubuntu VPS

`gottwoapples-master` is a tiny, stateless HTTP service that keeps the live list of public **GotTwoApples MP** servers in memory. Servers send a heartbeat every 30 seconds and disappear automatically 90 seconds after their last heartbeat (or immediately when they shut down).

Because everything stays in RAM, there is **no database to set up or back up** — if the VPS restarts, active game servers reappear automatically on their next heartbeat.

This guide assumes you have **never deployed a web service before** and starts from a brand-new **Ubuntu 24.04 LTS** VPS (1 vCPU / 512 MB–1 GB RAM is plenty).

---

## Before You Start

You need two things:

1. **A VPS running Ubuntu 24.04 LTS** (from Hetzner, DigitalOcean, Linode, Vultr, etc.) with SSH access.
2. **A domain or subdomain** (for example `master.yourdomain.com`) with a DNS **A record** pointing to your VPS's public IPv4 address (and an **AAAA record** if your VPS has IPv6).
   - In your domain registrar's DNS page, add:
     - **Type:** `A` · **Name:** `master` · **Value:** `<your-vps-ip>` · **TTL:** Auto / 300.

> **Tip:** Wait 1–5 minutes after adding the DNS record before running Caddy so Let's Encrypt can verify your domain.

---

## Quick Start: Docker Compose (recommended)

This runs the list service and Caddy (automatic HTTPS) together. The list service is never exposed directly; only Caddy listens on 80/443. The game's default list address is `https://servers.hykits.club`.

1. Point an **A record** for `servers.hykits.club` (or your own domain) at the server, and make sure ports **80** and **443** are free and open in the firewall.
2. Install Docker with the Compose plugin (`docker compose version` should work).
3. Clone and start:

   ```bash
   git clone --branch mp-v2 https://github.com/TideOPL/GotTwoApples.git /opt/gottwoapples-src
   cd /opt/gottwoapples-src/master/deploy
   docker compose up -d --build
   ```

   To use a different domain: `MASTER_DOMAIN=list.example.com docker compose up -d --build`.

4. Check it: `curl -s https://servers.hykits.club/healthz` should print `{"status":"ok",...}`.
5. Logs: `docker compose logs -f`. Update later: `git pull --ff-only && docker compose up -d --build`.

> Already running a reverse proxy (nginx, Traefik, another Caddy) on 80/443? Remove the `caddy` service from `docker-compose.yml`, publish the `master` service as `127.0.0.1:8080:8080`, set `TRUSTED_PROXY` to your proxy's address, and proxy your domain to `127.0.0.1:8080`.

The steps below are the manual alternative without Compose.

---

## Step 1: Log In and Update the VPS

From your computer's terminal (PowerShell on Windows, Terminal on macOS/Linux):

```bash
ssh root@YOUR_VPS_IP
```

Update packages and install basic build tools:

```bash
apt update && apt upgrade -y
apt install -y curl git build-essential ufw
```

---

## Step 2: Enable the Firewall

Allow SSH (so you don't lock yourself out!), HTTP (`80`), and HTTPS (`443`).
Notice we do **not** open port `8080` — `gottwoapples-master` listens only on `127.0.0.1:8080`, and **Caddy** handles all public HTTPS traffic.

```bash
ufw allow OpenSSH
ufw allow 80/tcp
ufw allow 443/tcp
ufw enable
ufw status
```

You should see ports `22`, `80`, and `443` allowed.

---

## Step 3: Build and Install `gottwoapples-master`

Choose **Option A (Native binary + systemd — recommended for small VPSes)** or **Option B (Docker)**.

### Option A: Native Binary + systemd (Recommended)

1. **Install Rust** (only needed to compile the binary):

   ```bash
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
   source "$HOME/.cargo/env"
   ```

2. **Clone the repository and build the release binary**:

   ```bash
   git clone --branch mp-v2 <YOUR_REPO_URL> /opt/gottwoapples-src
   cd /opt/gottwoapples-src/master
   cargo build --release --bin gottwoapples-master
   ```

3. **Install the binary and create a dedicated non-root user**:

   ```bash
   install -m 0755 /opt/gottwoapples-src/master/target/release/gottwoapples-master /usr/local/bin/gottwoapples-master
   useradd --system --no-create-home --shell /usr/sbin/nologin gottwoapples
   ```

4. **Install and start the systemd service**:

   ```bash
   cp /opt/gottwoapples-src/master/deploy/gottwoapples-master.service /etc/systemd/system/
   systemctl daemon-reload
   systemctl enable --now gottwoapples-master
   ```

5. **Check that it is running**:

   ```bash
   systemctl status gottwoapples-master
   curl -s http://127.0.0.1:8080/healthz
   ```

   Expected output:
   ```json
   {"status":"ok","active_servers":0,"uptime_secs":3}
   ```

### Option B: Docker (Alternative)

If you prefer Docker instead of installing Rust on the VPS:

```bash
apt install -y docker.io
systemctl enable --now docker

git clone --branch mp-v2 <YOUR_REPO_URL> /opt/gottwoapples-src
cd /opt/gottwoapples-src
docker build -f master/deploy/Dockerfile -t gottwoapples-master master

docker run -d \
  --name gottwoapples-master \
  --restart unless-stopped \
  -p 127.0.0.1:8080:8080 \
  -e TRUSTED_PROXY=127.0.0.1,172.16.0.0/12 \
  gottwoapples-master

curl -s http://127.0.0.1:8080/healthz
```

---

## Step 4: Set Up Automatic HTTPS with Caddy

Caddy is a lightweight web server that automatically gets and renews free Let's Encrypt HTTPS certificates.

1. **Install Caddy** (official Ubuntu repository):

   ```bash
   apt install -y debian-keyring debian-archive-keyring apt-transport-https
   curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/gpg.key' | gpg --dearmor -o /usr/share/keyrings/caddy-stable-archive-keyring.gpg
   curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt' | tee /etc/apt/sources.list.d/caddy-stable.list
   apt update && apt install -y caddy
   ```

2. **Copy the example Caddyfile and set your domain**:

   ```bash
   mkdir -p /var/log/caddy
   chown caddy:caddy /var/log/caddy
   cp /opt/gottwoapples-src/master/deploy/Caddyfile /etc/caddy/Caddyfile
   nano /etc/caddy/Caddyfile
   ```

   Change `master.example.com` on the first line to your real domain (e.g. `master.yourdomain.com`), then save (`Ctrl+O`, `Enter`, `Ctrl+X`).

3. **Reload Caddy**:

   ```bash
   caddy validate --config /etc/caddy/Caddyfile
   systemctl reload caddy
   ```

---

## Step 5: Test Your Public HTTPS Endpoint

From **your own computer** (not inside the VPS), test the full lifecycle:

1. **Health check**:
   ```bash
   curl -s https://master.yourdomain.com/healthz
   ```
   Expected: `{"status":"ok","active_servers":0,"uptime_secs":...}`

2. **Register a test server**:
   ```bash
   curl -s -X POST https://master.yourdomain.com/v1/heartbeat \
     -H "Content-Type: application/json" \
     -d '{
       "server_id": "0123456789abcdef0123456789abcdef",
       "secret": "test-secret-change-me",
       "name": "Test Lobby",
       "host_name": "Admin",
       "players": 1,
       "max_players": 16,
       "mp_version": "1.0.0",
       "proto_version": 3,
       "address": "https://example-lobby.trycloudflare.com",
       "uses_tunnel": true,
       "region": "US-East"
     }'
   ```

3. **Fetch the public server list**:
   ```bash
   curl -s "https://master.yourdomain.com/v1/servers?proto=3"
   ```

4. **Remove the test server**:
   ```bash
   curl -i -X DELETE https://master.yourdomain.com/v1/heartbeat/0123456789abcdef0123456789abcdef \
     -H "X-Server-Secret: test-secret-change-me"
   ```
   Expected: `HTTP/2 204` (No Content).

---

## Step 6: Updating Later

### If you used Option A (systemd)

```bash
cd /opt/gottwoapples-src
git pull --ff-only
cd master
cargo build --release --bin gottwoapples-master
install -m 0755 target/release/gottwoapples-master /usr/local/bin/gottwoapples-master
systemctl restart gottwoapples-master
systemctl status gottwoapples-master
```

### If you used Option B (Docker)

```bash
cd /opt/gottwoapples-src
git pull --ff-only
docker build -f master/deploy/Dockerfile -t gottwoapples-master master
docker stop gottwoapples-master && docker rm gottwoapples-master
docker run -d \
  --name gottwoapples-master \
  --restart unless-stopped \
  -p 127.0.0.1:8080:8080 \
  -e TRUSTED_PROXY=127.0.0.1,172.16.0.0/12 \
  gottwoapples-master
```

Active servers will re-register themselves within 30 seconds on their next heartbeat.

---

## Logs & Troubleshooting

- **View live master service logs:**
  ```bash
  journalctl -u gottwoapples-master -f
  ```
- **View Caddy HTTPS / proxy logs:**
  ```bash
  journalctl -u caddy -n 50 --no-pager
  ```
- **HTTPS certificate didn't issue?**
  - Double-check that your DNS `A` record points to your VPS IP (`dig +short master.yourdomain.com`).
  - Double-check ports 80 and 443 are open in `ufw status` **and** in your cloud provider's web firewall / security group.
- **Need to tune limits without editing the systemd file?**
  Create `/etc/gottwoapples-master.env`, add any `KEY=VALUE` lines from the table below, and run `systemctl restart gottwoapples-master`.

---

## Configuration Reference

All settings work via **environment variables** or **CLI flags** (CLI flags override environment variables):

| Env Variable | CLI Flag | Default | Description |
| --- | --- | --- | --- |
| `BIND_ADDR` | `--bind` | `127.0.0.1:8080` | IP and port to bind |
| `TRUSTED_PROXY` | `--trusted-proxy` | `none` | Honour `X-Forwarded-For` only when peer matches (`none`, `loopback`, `any`, or comma-separated IPs/CIDRs like `127.0.0.1,::1`) |
| `ENTRY_TTL_SECS` | `--ttl-secs` | `90` | Seconds before an unrefreshed server expires |
| `MAX_SERVERS` | `--max-servers` | `2000` | Global maximum number of active servers |
| `MAX_SERVERS_PER_IP` | `--max-servers-per-ip` | `20` | Maximum active servers allowed per client IP |
| `HEARTBEAT_MIN_INTERVAL_SECS` | `--heartbeat-min-interval-secs` | `10` | Minimum seconds between heartbeats for the same `server_id` |
| `LIST_RATE_PER_MIN` | `--list-rate-per-min` | `60` | Sustained `GET /v1/servers` requests/minute per IP |
| `LIST_BURST` | `--list-burst` | `20` | Burst allowance for `GET /v1/servers` per IP |
| `MAX_PLAYERS_LIMIT` | `--max-players-limit` | `64` | Upper limit accepted for `max_players` (1–64) |
| `RUST_LOG` | *(env only)* | `gottwoapples_master=info` | Log verbosity (`error`, `warn`, `info`, `debug`) |

## API Quick Reference

| Method & Path | Purpose | Notes |
| --- | --- | --- |
| `POST /v1/heartbeat` | Create or refresh a public server | JSON body (`server_id`, `secret`, `name`, `host_name`, `players`, `max_players`, `mp_version`, `proto_version`, `uses_tunnel`, `address` or `port`, optional `region`) |
| `DELETE /v1/heartbeat/{server_id}` | Remove a server immediately | Requires header `X-Server-Secret: <secret>` (or `Authorization: Bearer <secret>`) |
| `GET /v1/servers` | List active servers | Optional `?proto=3` filter; sorted by `players` desc, then `name` asc |
| `GET /healthz` | Liveness / health probe | Returns `{"status":"ok","active_servers":N,"uptime_secs":S}` |
