# 24/7 Dedicated Server in Docker

Runs `gottwoapples-mp-server` on a Linux server around the clock and lists it in the in-game **Server Browser**.

It needs the server list from [`master/deploy`](../../master/deploy/README.md) running on the **same machine**: the game server joins its Docker network and announces itself to it at `http://master:8080`.

## Setup

1. Open the game port for UDP in the firewall (Docker opens it in iptables, but a cloud or host firewall may still block it):

   ```bash
   ufw allow 27460/udp
   ```

2. Configure:

   ```bash
   cd GotTwoApples/mp-server/deploy
   cp .env.example .env
   curl -4 https://ifconfig.me      # this server's public IPv4
   nano .env                        # set PUBLIC_ADDRESS=<that IP>:27460, SERVER_NAME, MAX_PLAYERS
   ```

3. Start:

   ```bash
   docker compose up -d --build
   docker compose logs -f           # wait for "Server list: listed in the public server browser"
   ```

Players then find it in **Server Browser**, or join by address with `<IP>:27460`. Any hostname whose DNS points at this server also works, e.g. `servers.hykits.club:27460`.

## Day to day

| What | Command |
| --- | --- |
| Logs | `docker compose logs -f` |
| Console (`status`, `players`, `kick <name> [reason]`, `help`) | `docker attach gottwoapples-mp`, then detach with **Ctrl+P, Ctrl+Q** (Ctrl+C stops the server) |
| Restart | `docker compose restart` |
| Stop | `docker compose down` |
| Update | `git pull --ff-only && docker compose up -d --build` |

It restarts by itself after crashes and reboots (`restart: unless-stopped`).

## How it behaves

- **Host role:** there is no in-game host. The longest-connected player drives time of day and weather, and this passes on automatically when they leave.
- **Chat commands (kick, /tp, time, weather):** nobody gets them automatically on a dedicated server. Give OP from the server console: `docker attach gottwoapples-mp`, then `op <id|name>` (`deop` to remove, `players` to list). Detach with Ctrl+P then Ctrl+Q; Ctrl+C would stop the server. OP is lost when that player leaves. Set `MP_HOST_ADMIN=true` only on a private server whose first player is trusted.
- **Kicking:** players can't kick each other. Only the console can.
- **Unlisting:** set `LISTED=false` in `.env` and run `docker compose up -d`. The server is then reachable only by address. A stopped server also drops out of the list, after at most 90 s.

## Settings (`.env`)

| Variable | Default | Meaning |
| --- | --- | --- |
| `PUBLIC_ADDRESS` | (required) | `ip:port` players connect to, as shown in the Server Browser |
| `SERVER_NAME` | `GotTwoApples 24/7` | Name in the Server Browser (32 characters max) |
| `MAX_PLAYERS` | `16` | 1 to 64 |
| `LISTED` | `true` | Show in the Server Browser |
| `GAME_PORT` | `27460` | UDP port opened on this machine (keep it equal to the port in `PUBLIC_ADDRESS`) |
