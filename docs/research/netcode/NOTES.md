# Netcode: can co-op drive GTA VI's own remote players (clone sync)?

Research for the board task "Research: does GTA VI 1.0.2.1 still contain RAGE's network object / clone
sync, and could co-op drive the game's own remote players?". No trainer or server code was changed.
Everything is **static** analysis of `G:\GTA 6 Xbox\GTA 6 Xbox dump\game_scarlett_master.exe`
(GTA VI Xbox Series 1.0.2.1, SHA-256 `e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993`)
plus reading larp's source (github `larpcity/larp`) and the installed `larp.exe` (LarpCity v1.2.4).
Nothing was run in the game.

## Verdict, in plain words

**No.** As far as people and cars go, this build is a single-player build. There is no clone system the
trainer could feed:

1. Every script entry point that, in RAGE games, talks to the network-object (clone) manager is a
   **constant stub**: "is this entity networked?" always answers no, "who owns it?" always answers
   nobody, "do I control it?" always answers yes, "request control" and "unregister" do nothing. The six
   "replicated object" natives are stubs too.
2. The game only knows **one player**: player index 0 is the local ped, every other index maps to no ped
   ("is player 1 active?" is literally `player == 0`). A remote player has no slot to live in.
3. The build's native table has **no session, network-ID, script-host or broadcast natives at all**
   (only 102 NETWORK natives survive, against several hundred in GTA V).
4. What networking code remains is a UDP **socket transport** and **Xbox platform services** (user,
   presence, store, Xbox Live HTTP). Under larp the transport never even comes up: larp tells the game
   "no connectivity", and only lets traffic through to 127.0.0.1.

**Recommendation: option (c)** — keep our scripted copies, but drive them the way GTA V drives its clones:
every frame feed the copy's locomotion a *desired move blend ratio* and *desired heading* taken from the
sender, and correct its position gently, instead of the current hidden-leader + follow-offset task.
This build has all the natives needed (section 4); none of them are in `rvas.json` yet.

## Summary table

| Question | Answer | Evidence (section) |
|---|---|---|
| 1. Network object manager / clone sync present? | No reachable one. All entity-networking natives are stubs; player model is one player; no session/net-id natives; no netObject/sync-tree strings; no ECS component tied to networking. Unreferenced dead code cannot be ruled out statically, but nothing can create or feed a clone. | 1.1–1.6 |
| 2. Reachable without a live session? | Nothing to reach. The stubs answer the same with or without a session; the transport needs XNetworking connectivity level 3/4 before it opens a socket; there is no player slot but 0. | 2 |
| 3. What networking does the game use, does larp provide it? | Winsock UDP/TCP (25 imports), WinHTTP, libHttpClient (Xbox Live HTTP), XNetworking via the GDK runtime. larp implements them as an **offline console**: loopback only, connectivity hint "none", security info unreachable. | 3 |
| 4. Options | (a) drive the clone system: not feasible. (b) borrow pieces (blender, clone create): nothing to borrow. (c) improve scripted copies: feasible, recommended. | 4 |

## Method and tools (all in [`tools/`](tools/), run with `python -I`)

- [`tools/netre.py`](tools/netre.py): disassembler / xref / pointer / string helper (function bounds from
  `.pdata`). E.g. `python -I tools/netre.py "E:/Gta 6 xbox/re-tools/pylib" "<exe>" dis NAME=0x04C14A70`.
- [`tools/classify_natives.py`](tools/classify_natives.py): for each native in a list, proves the
  name→handler mapping from the exe (each handler embeds its own 64-bit hash: `movabs rcx, <hash>` on the
  `argc < 0` path) and classifies it **STUB** (no call besides the script lock/unlock), **GLOBAL** or
  **REAL**, with the constant it returns. Output: [`disasm/natives-net-classified.tsv`](disasm/natives-net-classified.tsv)
  (128 network-flavoured natives from [`natives-net.json`](natives-net.json): 28 STUB, 100 REAL, all 128
  identities proven) and [`disasm/natives-motion-classified.tsv`](disasm/natives-motion-classified.tsv).
- [`tools/all_handlers.py`](tools/all_handlers.py): enumerates every native handler in the exe by its
  self-hash store.
- [`tools/channels.py`](tools/channels.py): maps the game's diagnostic log channels to code (see 1.5).
- [`tools/make_dumps.py`](tools/make_dumps.py): regenerates every dump in [`disasm/`](disasm/).
- [`tools/check_notes.py`](tools/check_notes.py): the self-check (see "Check" at the end).

Native names come from VISE `profiles/natives.1.0.2.1.json` (github `letilav0/VISE`, names from
rage.tools); only names were taken from it, every handler RVA was re-proven from our exe.

How natives work in this build (same as in `../sync-state/NOTES.md`): a handler takes a native context
(`ctx+0` args, `ctx+8` ret, `ctx+0x10` argc), takes the script lock (`call 0x4b40`), unpacks arguments,
calls a typed implementation and leaves through `jmp 0x4d9dab0`.

---

## 1. Is there a network object manager / clone sync?

### 1.1 The script entry points are stubs

In GTA V these natives sit directly on the network object manager (an entity's `netObject`: networked?
owner? control?). Here every one of them returns a constant without even resolving the entity handle:

```
==== NETWORK_GET_ENTITY_IS_NETWORKED @ 0x4c14a70
0x04c14a76: cmp      dword ptr [rcx + 0x10], 0      ; argc < 0 -> write own hash (identity path)
0x04c14a89: call     0x4b40                         ; script lock
0x04c14a8e: mov      rax, qword ptr [rsi + 8]       ; ctx->ret
0x04c14a95: mov      qword ptr [rax], 0             ; always "not networked"; the entity is never looked at
0x04c14aa2: jmp      0x4d9dab0                      ; unlock, return
0x04c14aaa: movabs   rcx, 0xb8623387387d86a6        ; its own hash
==== _NETWORK_GET_ENTITY_OWNER @ 0x4c14ac0
0x04c14ae5: mov      qword ptr [rax], 0xff          ; always "no player"
==== NETWORK_HAS_CONTROL_OF_NETWORK_ID @ 0x4c14ee0
0x04c14f05: mov      qword ptr [rax], 1             ; always "you control it"
==== NETWORK_REQUEST_CONTROL_OF_NETWORK_ID @ 0x4c152b0
0x04c152c5: call     0x4b40                         ; lock ...
0x04c152ca: mov      rcx, rsi
0x04c152d2: jmp      0x4d9dab0                      ; ... unlock: does nothing
```

All 28 stubs among the 128 network-flavoured natives (machine-checked; "—" = returns nothing):

| Native | Hash | Handler | Class | Returns / impl |
|---|---|---|---|---|
| NETWORK::NETWORK_GET_ENTITY_IS_NETWORKED | `0xB8623387387D86A6` | `0x04c14a70` | STUB | 0 |
| NETWORK::_NETWORK_GET_ENTITY_OWNER | `0xBC36A7C1593F878B` | `0x04c14ac0` | STUB | 0xff |
| NETWORK::_GET_PHYSICAL_ENTITY_OWNER_PLAYER | `0x3DF2532E5ACD9A72` | `0x03c0bfe0` | STUB | 0xff |
| NETWORK::NETWORK_HAS_CONTROL_OF_NETWORK_ID | `0x1FDEAE79B2C9F8F0` | `0x04c14ee0` | STUB | 1 |
| NETWORK::NETWORK_REQUEST_CONTROL_OF_NETWORK_ID | `0xD050042F598F4C99` | `0x04c152b0` | STUB | — |
| NETWORK::SET_NETWORK_ID_EXISTS_ON_ALL_MACHINES | `0x77059C371FA17E57` | `0x04c16f00` | STUB | — |
| NETWORK::NETWORK_UNREGISTER_NETWORKED_ENTITY | `0x446FC7298C97197C` | `0x04c15ec0` | STUB | — |
| NETWORK::_SET_LOCAL_PED_NETWORK_VISIBLE | `0x0A928622DD3031B6` | `0x04c16e00` | STUB | — |
| NETWORK::_IS_REPLICATED_OBJECT_REGISTERED | `0x217B4D9EE3A7E6BB` | `0x04c143e0` | STUB | 0 |
| NETWORK::_IS_REPLICATED_OBJECT_LOCAL | `0x92C37C7C312577E2` | `0x04c14390` | STUB | 1 |
| NETWORK::_HAS_CONTROL_OF_REPLICATED_OBJECT | `0x3B2296A3689A826F` | `0x04c13e90` | STUB | 1 |
| NETWORK::_GET_LOCAL_ID_OF_REPLICATED_OBJECT | `0xF4E94F908573B33D` | `0x04c13550` | STUB | 0 |
| NETWORK::_NETWORK_SET_REPLICATED_OBJECT_FLAGS | `0xB84489C0821288C7` | `0x04c15430` | STUB | — |
| NETWORK::_UNREGISTER_REPLICATED_OBJECT | `0xE62A9E552D9C4407` | `0x04c180e0` | STUB | — |
| NETWORK::NETWORK_IS_SIGNED_ONLINE | `0x68F3A3FA45CE9514` | `0x04c15260` | STUB | 0 |
| NETWORK::_CAN_ACCESS_MULTIPLAYER | `0x6DB0EED6AECC307E` | `0x04c12540` | STUB | 0 |
| NETWORK::NETWORK_IS_HOST_OF_THIS_SCRIPT | `0x19F9E54A7C32665E` | `0x04c15040` | STUB | 1 |
| NETWORK::NETWORK_GET_THIS_SCRIPT_IS_NETWORK_SCRIPT | `0x9616ACA1D6EF9966` | `0x04c14cb0` | STUB | 0 |
| NETWORK::NETWORK_IS_IN_TUTORIAL_SESSION | `0x3BCD389ECE902BE9` | `0x04c15090` | STUB | 0 |
| NETWORK::NETWORK_GET_PLAYER_FROM_GAMER_HANDLE | `0x0A5F5B6231A09763` | `0x04c14bb0` | STUB | 0xff |
| NETWORK::NETWORK_BAIL | `0x12B59CE98E74147F` | `0x04c14800` | STUB | — |
| NETWORK::NETWORK_CAN_BAIL | `0x7B86339EA7F31BBC` | `0x04c148a0` | STUB | 0 |
| NETWORK::NETWORK_CHECK_ACCESS_AND_ALERT_IF_FAIL | `0x8B21E109D57EED56` | `0x04c14960` | STUB | 0 |
| NETWORK::NETWORK_HANDLE_FROM_FRIEND | `0x281E882D2BA347E8` | `0x04c14d00` | STUB | — |
| NETWORK::_NETWORK_GET_FRIEND_COUNT | `0xFABC43C22287F902` | `0x04c14b10` | STUB | 0 |
| NETWORK::REMOVE_ALL_STICKY_BOMBS_FROM_ENTITY | `0x47D536F28EAECA0B` | `0x04c16250` | STUB | — |
| ENTITY::SET_ENTITY_CAN_ONLY_BE_DAMAGED_BY_SCRIPT_PARTICIPANTS | `0xBEA94C66007C50AC` | `0x03c133d0` | STUB | — |
| PLAYER::GET_PLAYER_INDEX | `0x26A8372BB81C7A4F` | `0x04501320` | STUB | 0 |
| NETWORK::NETWORK_GET_PLAYER_INDEX_FROM_PED | `0xDA9EFD8793F1D1FE` | `0x04c14c00` | REAL | impl `0x4c1df30` |
| NETWORK::NETWORK_IS_PLAYER_ACTIVE | `0x968C1ECA47202CF2` | `0x04c15140` | REAL | impl `0x6382f0` |
| NETWORK::NETWORK_IS_PLAYER_A_PARTICIPANT | `0x4834287BC35A7093` | `0x04c150e0` | REAL | impl `0x4c1dd80` |
| NETWORK::NETWORK_IS_PLAYER_INDEX_VALID | `0xA1256E98DAA5A109` | `0x04c151a0` | REAL | impl `0x4c1dd70` |
| PLAYER::GET_PLAYER_PED | `0x2DFE46C8D8A0DAA1` | `0x045013e0` | REAL | impl `0x4b02e0` |
| NETWORK::_REGISTER_REPLICATED_OBJECT_ASYNC | `0xDD0A6164C4CC9BD9` | `0x04c161b0` | REAL | impl `0x4c1cd20` |
| NETWORK::GET_NETWORK_TIME | `0x605594B785AB7801` | `0x04c13730` | REAL | impl `0x21469c0` |
| NETWORK::NETWORK_SET_VEHICLE_DRIVEN_LOCATION | `0x07B414C1EA578383` | `0x04c154c0` | REAL | impl `0x2146990` |
| DECORATOR::_DECOR_REGISTER_NETWORKED | `0x7748093DBA78C8B0` | `0x03cda630` | REAL | impl `0x3cda930` |
| NETWORK::NETWORK_HANDLE_FROM_PLAYER | `0x938C494CC7714D47` | `0x04c14db0` | REAL | impl `0x4c1deb0` |
| NETWORK::NETWORK_RESURRECT_LOCAL_PLAYER | `0x557C530415DC3B61` | `0x04c15360` | REAL | impl `0x4c1dad0` |
| PED::_SET_REMOVE_PED_NETWORKED | `0x0AA5AD4EC65D03A5` | `0x04bdb460` | REAL | impl `0x190e9e0` |

The REAL ones in the second half are what remains "network" and is not entity sync: player-index
helpers (1.2), `GET_NETWORK_TIME` (a plain `jmp 0x5f2ef0` to a clock), `NETWORK_SET_VEHICLE_DRIVEN_LOCATION`
(sets a byte at `+0x399` of the current script thread's object), `_DECOR_REGISTER_NETWORKED` (registers a
decorator, flag only), gamer handles (Xbox user ids), respawn of the local player, the network spawn-point
search (`_NETWORK_SPAWN_*`, used for respawns), tunables and store/commerce. The full list with the
callee of each is [`disasm/natives-net-classified.tsv`](disasm/natives-net-classified.tsv).

`_REGISTER_REPLICATED_OBJECT_ASYNC` is REAL: it resolves a script resource id through the current script
thread's resource registry and
returns an async token. We did not trace its callees further; since all six companions (registered?
local? control? local id, flags, unregister) are constant stubs, nothing can ever see such an object as
remote.

```
==== register_replicated_object_async @ 0x4c1cd20
0x04c1cd5f: mov      rcx, qword ptr [rax + 0x1478]  ; script thread's resource registry
0x04c1cd74: mov      rcx, qword ptr [rax + 0x148]
0x04c1cd7b: mov      edx, dword ptr [rax + 0x144]   ; binary search over the thread's resources
```

### 1.2 The game knows one player

```
==== PLAYER::GET_PLAYER_PED @ 0x45013e0
0x0450140a: mov      dl, byte ptr [rax]             ; player index (u8)
0x0450140c: call     0x4b02e0
==== get_player_ped @ 0x4b02e0
0x004b02f0: cmp      dl, 0xff
0x004b02f3: je       0x4b0317                       ; 0xFF -> local player ped
0x004b02f7: call     0x4b0330
==== player_index_to_ped @ 0x4b0330
0x004b0330: test     cl, cl
0x004b0332: jne      0x4b033c
0x004b0334: mov      rax, qword ptr [rip + 0xa6a6afd]   ; -> rva 0xab56e38 = local_player_ped (existing rvas key)
0x004b033b: ret
0x004b033c: xor      eax, eax                       ; every other player index: no ped
0x004b033e: ret
==== is_player_active @ 0x6382f0
0x006382f0: test     cl, cl                         ; NETWORK_IS_PLAYER_ACTIVE(player)
0x006382f2: sete     al                             ; active  <=>  player == 0
0x006382f5: ret
==== is_player_a_participant @ 0x4c1dd80
0x04c1dd94: jmp      0x688e20
==== player_is_zero @ 0x688e20
0x00688e20: test     ecx, ecx                       ; participant  <=>  player == 0
0x00688e22: sete     al
==== is_player_index_valid @ 0x4c1dd70
0x04c1dd70: cmp      cl, 0x20                       ; indices 0..31 are "valid" (an array size, not players)
0x04c1dd73: setb     al
==== netplayer_index_from_ped @ 0x4c1df30
0x04c1df4f: call     0x526e340                      ; ped handle -> CPed*
0x04c1df59: mov      ecx, dword ptr [rax + 0x9c]    ; entity id
0x04c1df5f: call     0x4e52850                      ; has ECS component slot 0x33?
0x04c1df64: dec      al                             ; yes -> 0 (player 0), no -> 0xFF
0x04c1df68: mov      al, 0xff
==== ped_has_player_control_comp_body @ 0x4e52860
0x04e52882: add      ecx, 0x33                      ; CPedECS slot 0x33 = VISE "CPedPlayerControlComponent"
0x04e52885: cmp      word ptr [rax + rcx*2], -1
```

So "which player is this ped?" is answered by "does it have the player-control component?" and the answer
can only be 0 or none. We found no player table behind these: a player index goes straight to the
local-player global. (The trainer's `net_player_pool` / `get_net_player` / `get_ped_net_player` keys are
named "net" by the trainer, not by the game: `get_ped_net_player` reads a record through the ped's ECS
component `0x4a`, `get_net_player` looks an id up in the pool at `0xa02ceb8`; both are dumped in
[`disasm/natives-players.txt`](disasm/natives-players.txt). Neither touches networking.)

### 1.3 What is missing entirely

[`tools/all_handlers.py`](tools/all_handlers.py) finds 6,843 distinct native self-hashes in the exe; the
VISE catalogue names 6,816 of them (the other hits are the byte pattern inside ordinary code, not
handlers) and has no placeholder names. Its NETWORK namespace has **102 natives**. None of them is a
session native (`NETWORK_IS_SESSION_ACTIVE`/`STARTED`, join/host), a network-id native
(`NETWORK_GET_NETWORK_ID_FROM_ENTITY` / `..._ENTITY_FROM_NETWORK_ID`), a script-host / participant-list
native, a broadcast-data native, or an entity-control request (`NETWORK_REQUEST_CONTROL_OF_ENTITY`). In
GTA V these are the glue every multiplayer script uses; here they are not even registered.
(These counts depend on the VISE catalogue and are not re-checked by `check_notes.py`; the 128 natives
we cite are.)

### 1.4 Strings and type names

The game's own RTTI is stripped and most of its names are hashed, so this is weak evidence on its own:
`python -I tools/netre.py <pylib> <exe> str "(?i)netobj|CNetObj|NetworkObjectMgr|SyncTree|DataNode|netBlender|NetGamePlayer|netPlayerMgr|CloneCreate|clone_create"`
finds 0 strings. What is there is Xbox platform code (machine-checked):

| String RVA | Section | String |
|---|---|---|
| `0x678555a` | .rdata | XNetworkingQueryPreferredLocalUdpMultiplayerPortAsync |
| `0x6785663` | .rdata | XNetworkingQuerySecurityInformationForUrlAsync |
| `0x6785715` | .rdata | XUserGetTokenAndSignatureAsync |
| `0x614f638` | .rdata | https://sessiondirectory.xboxlive.com/connections/ |
| `0x5fc1208` | .rdata | MultiplayerManager |
| `0x5fc1230` | .rdata | MultiplayerActivity |
| `0x6e01390` | .data | .?AU?$Allocator@VMultiplayerManager@manager@multiplayer@services@xbox@@@services@xbox@@ |
| `0x677d040` | .rdata | UdpTimeoutDur |

`xbox::services::multiplayer::manager::MultiplayerManager` is Microsoft's Xbox Live lobby/session
library (XSAPI), linked into the title: it manages Xbox Live session documents (who is in a party,
invites), not game entities. The three GDK function names are passed to the game's logger from the
transport code (`0x41e1860`, `0x41e49f0`, `0x41f1150`).

### 1.5 What network code does exist: a transport and platform services

Release builds keep only a few log channels. Each log call passes a channel record
(`{u32 name hash, u32 level, parent, prev}`), a severity, the source line and a message hash.
[`tools/channels.py`](tools/channels.py) finds every call to the two log functions (`0x2675a0`,
`0x57d1ec0`) and groups them by top-level channel (machine-checked):

| Top channel | Hash | Channels | Log calls | Functions |
|---|---|---|---|---|
| `0x6dd5b58` | `0x9a1d80f4` | 19 | 1017 | 404 |
| `0x6cb4b08` | `0x6e62a433` | 53 | 868 | 475 |
| `0x6ddf668` | `0xbd1b4f06` | 33 | 339 | 240 |
| all | — | 131 | 2753 | 1199 |

- `0x6dd5b58` is the network transport: the UDP socket code below logs to its child `0x6cb48a0`; 478 of
  its 1,017 calls are in `0x41c0000–0x41fffff` (sockets, socket list, network state, the XNetworking
  calls), 185 in `0x3da0000–0x3ddffff`, the rest spread thinly.
- `0x6cb4b08` has 503 of its 868 calls in `0x3da0000–0x3ddffff` and 138 in `0x3eb0000–0x3ecffff`. No
  Winsock call site is in either range; we did not examine this code further.
- `0x6ddf668` is spread over other code (92 calls in `0x32xxxxx`, 41 in `0x26xxxxx`, 33 in `0x22xxxxx`,
  30 in `0x27xxxxx`, …); not examined.

The transport is RAGE's familiar socket layer: a list of sockets (head `0x9a43980`) that is (re)opened
when a network-state byte (`0x9a43970`) becomes 2:

```
==== udp_socket_open @ 0x41e6680
0x041e6696: mov      ecx, 2                         ; AF_INET
0x041e669b: mov      edx, 2                         ; SOCK_DGRAM
0x041e66a0: mov      r8d, 0x11                      ; IPPROTO_UDP
0x041e66a6: call     qword ptr [rip + 0x25ad6b4]    ; -> rva 0x6793d60 WS2_32!socket
0x041e66c7: mov      r8d, 0x3005                    ; setsockopt SO_RANDOMIZE_PORT (ws2def.h)
0x041e6742: call     qword ptr [rip + 0x25ad578]    ; -> rva 0x6793cc0 WS2_32!bind (configured port)
0x041e679f: mov      word ptr [rdx + 2], 0          ; on failure retry with port 0
0x041e67a9: call     qword ptr [rip + 0x25ad511]    ; bind
0x041e6868: mov      r8d, 0x20                      ; setsockopt SO_BROADCAST
==== net_state_set @ 0x1dec210
0x01dec235: mov      byte ptr [rip + 0x7c57735], bl     ; -> rva 0x9a43970 network state
0x01dec248: mov      rsi, qword ptr [rip + 0x7c57731]   ; -> rva 0x9a43980 socket list
0x01dec263: call     0x41e6680                          ; state 2: (re)open every socket
```

This layer carries bytes; it knows nothing about peds or cars. We found no consumer above it that looks
like entity sync (its three socket creators are `0x41e60d0`, `0x41e86a0`, `0x41f2480`, all inside the
same transport region, which also has a TCP connect path at `0x41e2dd0`). Other Winsock users, not
investigated: `0x21588b9` (recvfrom) and `0x2158d39` (sendto), whose addresses are taken by `0x217eb66`
(I/O callbacks handed to something), and `0x28c63c0`, which opens a TCP listener (`0x28c7320`:
socket/bind/listen/accept) and a TCP connect (`0x58aaf80`) — the shape of a development-tool link.

### 1.6 Per-entity net object, clone-create paths, ECS

- **Entity field pointing to a net object**: none found. The natives that would read one (1.1) do not
  touch the entity. VISE's ECS catalogue (77 ped, 51 vehicle and 31 object components plus 68
  polymorphic ones, each with the natives that read or write it) lists only two network-named natives
  touching any component: `NETWORK::_NETWORK_SPAWN_CONFIG_SET_PLAYER` (respawn search setup) and
  `PED::_SET_REMOVE_PED_NETWORKED` (ped components VISE leaves unnamed).
- **Clone-create path**: none found. `PED::_CLONE_PED_ASYNC` is the single-player "copy this ped" native.
  The ped factory the trainer hooks (`ped_factory_create_ped`, `0x0dc3fb0`) takes model, look, owner,
  params and a flag; we did not search for other creation paths.
- **Limit of static analysis**: unreferenced code with no strings or RTTI is invisible. Fragments of a
  net object system could be linked in. It would not matter: nothing scripts or the trainer can call
  reaches it, it has no player slots to attach remote players to (1.2), and its wire format would be
  unknown.

---

## 2. Reachable without a live online session?

There is nothing to reach on the entity side: the stubs return the same constants whatever the session
state, and the player model has no slot but 0. On the transport side, sockets are only opened when the
network state is 2, and the state only goes to 2 when **XNetworking reports internet connectivity**:

```
==== net_is_up_body @ 0xf9d80
0x000f9d9a: call     0x55e0e30                      ; XNetworkingGetConnectivityHint(&hint)
0x000f9da1: mov      eax, dword ptr [rsi]           ; hint.connectivityLevel
0x000f9da6: add      eax, -3
0x000f9da9: cmp      eax, 2
0x000f9dac: setb     al                             ; up only for level 3 (internet) or 4 (constrained internet)
==== xnetworking_get_connectivity_hint @ 0x55e0e30
0x055e0e50: lea      rdx, [rip + 0x960329]          ; -> rva 0x5f41180 interface id
0x055e0e57: lea      rcx, [rip + 0x960312]          ; -> rva 0x5f41170 XNetworking provider id
0x055e0e74: mov      rax, qword ptr [rax + 0x78]    ; vtable slot 0x78 = GetConnectivityHint
==== net_state_poll @ 0x266ea0
0x00266eb9: call     0xf9d50                        ; net_is_up (false if byte 0x9a43a4a forces offline)
0x00266edf: mov      cl, 2
0x00266ee1: call     0x1dec210                      ; state := 2 (one of net_state_set's 4 callers)
==== net_sockets_allowed @ 0x41e1e10
0x041e1e10: cmp      byte ptr [rip + 0x5861b59], 2  ; -> rva 0x9a43970 network state == 2
0x041e1e17: sete     al
0x041e1e1a: and      al, byte ptr [rip + 0x5861c28] ; -> rva 0x9a43a48 transport initialised
==== socket_user_2 @ 0x41e86a0
0x041e86c5: call     0x41e1e10
0x041e86e9: call     0x41e64e0                      ; create a socket only when allowed
```

| GUID RVA | GUID | Meaning |
|---|---|---|
| `0x5f41170` | {37e56907-2f10-41e8-b72f-36edb185331a} | XNetworking provider id (= larp `xnetworking::PROVIDER`) |
| `0x5f41180` | {bf2346b2-39af-4658-b5ea-44713c7e83b3} | interface id the title asks for (= larp `xnetworking::IID_2026`) |

Under larp that hint is "level 1, none" (section 3), so the game's own transport never opens a socket.

---

## 3. What networking the game uses, and what larp provides

Imports (machine-checked; call sites are the instructions that call through the import slot):

| Import | IAT slot | Call sites |
|---|---|---|
| WS2_32.dll!socket | `0x6793d60` | `0x41e66a6`, `0x41e2fe1`, `0x28c734f`, `0x58aafab` |
| WS2_32.dll!bind | `0x6793cc0` | `0x41e6742`, `0x41e67a9`, `0x28c736c` |
| WS2_32.dll!sendto | `0x6793d48` | `0x41e75a6`, `0x2158dcc` |
| WS2_32.dll!recvfrom | `0x6793d30` | `0x41e80ae`, `0x2158a56` |
| WS2_32.dll!connect | `0x6793cd0` | `0x41e2e20`, `0x58aafc8` |
| WS2_32.dll!listen | `0x6793d20` | `0x28c737f` |
| WS2_32.dll!accept | `0x6793cb8` | `0x28c73df` |
| WINHTTP.dll!WinHttpConnect | `0x6793e58` | `0x41e02a3`, `0x55e433d` |
| libHttpClient.GDK.dll!HCHttpCallPerformAsync | `0x6794018` | `0x5f40210` |

In all: 25 imports from `WS2_32.dll`, 15 from `WINHTTP.dll`, 38 from `libHttpClient.GDK.dll` (Xbox Live
REST calls), 3 from `bcrypt.dll`; XNetworking / XUser come through the GDK runtime's provider objects (2).

**larp provides all of it as an offline console.** From larp's source (`crates/larp-hle/src/modules/net.rs`,
`xnetworking.rs`, github `larpcity/larp`, imported 2026-12-05):

- Winsock/WinHTTP calls the title imports are vetted: `connect`/`sendto`/`WSASendTo`/`WSASendMsg` to
  anything but `127.0.0.0/8` and `::1` fail with `WSAENETUNREACH`; a bind to all interfaces is narrowed to
  loopback; name lookups other than `localhost`/IP literals fail; `WinHttpConnect` to a non-loopback host
  fails.
- XNetworking: connectivity hint = level 1 ("none"), never changes; the preferred UDP multiplayer port is
  3074; security information (the service's allow list) is unreachable, so no certificate passes.
- The installed `larp.exe` (v1.2.4) contains that module (machine-checked strings):

| larp.exe string |
|---|
| bind narrowed to loopback |
| datagram blocked |
| connect blocked |
| reverse lookup blocked |
| security information: offline |
| XUserAddAsync: the offline local user |

`logs\play.log` shows the binding: "bound game_scarlett_master.exe: 96 hle, 419 host, 72 title,
0 missing" (96 of the game's imports go to larp's own implementations, this module's among them) and
"bound libhttpclient.gdk.dll: 27 hle, 171 host" (the title's HTTP library is bound the same way).

So even if the game had a clone system, two games under larp could not talk to each other through it
without changing larp. The trainer's own UDP (co-op) is a different matter: its sockets come from the
trainer DLL, not from the title's imports, and a co-op session between two PCs (2026-12-07) already
exchanged time and weather.

---

## 4. Options

| Option | Feasible? | Effort | Risk | Why |
|---|---|---|---|---|
| (a) Drive the game's clone system from the trainer (inject remote players as clones, feed sync data) | **No** | — | — | There is no reachable clone system (1.1–1.3), no player slot but 0 (1.2), and its transport would be offline under larp anyway (2, 3). We would have to write a network-object layer into the engine ourselves. |
| (b) Borrow pieces: the network blender (clone smoothing) or a clone-create function | **No** | — | — | No blender or clone-create path is reachable or identifiable in this build. The parts GTA V's clones use that *do* exist here are single-player systems (locomotion, tasks): using them is option (c). |
| (c) Keep scripted copies and improve them | **Yes** | about 1–2 weeks of trainer work plus in-game tuning | low–medium | Everything runs through natives the build has (below). Main risks: tasks fighting each other, unknown argument meanings until tested. |

### Recommendation: (c), "blender emulation"

In GTA V a clone ped walks naturally because its locomotion (motion task) is fed the owner's *desired
move blend ratio* and *heading*, while a blender pulls its position toward the owner's predicted position.
We can do the same with copies:

1. **Sender** (`coop_local_actions_and_looks`): also send the local ped's desired move blend ratio
   (`GET_PED_DESIRED_MOVE_BLEND_RATIO`) and current move blend ratio x/y (`GET_PED_CURRENT_MOVE_BLEND_RATIO`)
   — a few bytes in the `ActionState` ext record.
2. **Receiver**, each frame, per on-foot copy (no hidden leader ped):
   - target = `coop::interp` Hermite position/heading at render time (already there);
   - `SET_PED_DESIRED_HEADING` toward the target's direction of travel;
   - give the copy one long-lived move task toward a point ahead of the target
     (`TASK_GO_STRAIGHT_TO_COORD`, re-issued only when the target moves away from it), and
     `SET_PED_DESIRED_MOVE_BLEND_RATIO` = the sender's value (or `_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED`
     for the measured speed, which respects that ped's walk style) every frame;
   - correct the remaining position error softly (small velocity nudge; snap only past a few metres —
     the existing light position set);
   - actions: `_TASK_FORCE_SHOOT_AT_COORD_WHILE_AIMING` instead of `TASK_COMBAT_PED` at a hidden target
     ped (what the receiver does today), `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD`
     for moving while aiming, `TASK_JUMP` / `TASK_CLIMB` instead of a velocity kick, `FORCE_PED_MOTION_STATE`
     for stance changes the loco component cannot do.
3. Cars stay as they are (velocity + pull); `SET_VEHICLE_FORWARD_SPEED` is available if needed.

Implementations behind those natives (machine-checked: each handler calls that impl; argument layouts read
from the handlers, see [`disasm/motion.txt`](disasm/motion.txt)). None of these are in `rvas.json` yet;
the trainer's existing `task_follow_to_offset` key (`0x44e7d90`) is the same kind of impl, for
`TASK_FOLLOW_TO_OFFSET_OF_ENTITY`.

| Native | Handler | Impl | Impl arguments |
|---|---|---|---|
| TASK::SET_PED_DESIRED_MOVE_BLEND_RATIO | `0x044c3900` | `0x44edb50` | (CPed*, f32 mbr) |
| TASK::GET_PED_DESIRED_MOVE_BLEND_RATIO | `0x044bf300` | `0x44f5840` | (CPed*) -> f32 |
| PED::GET_PED_CURRENT_MOVE_BLEND_RATIO | `0x04bcc240` | `0x4be9fe0` | (CPed*, f32* x, f32* y) -> bool |
| PED::_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED | `0x04bd3050` | `0x4be6210` | (CPed*, f32 speed) -> f32 |
| PED::SET_PED_DESIRED_HEADING | `0x04bd89b0` | `0x4be1470` | (CPed*, f32 heading) |
| TASK::TASK_GO_STRAIGHT_TO_COORD | `0x044c5be0` | `0x44e7260` | (&ScriptHandle ped, &copy of arg cells 2–11: probably coords then speed/timeout/heading/slide as in GTA V, unconfirmed) |
| TASK::_TASK_FORCE_SHOOT_AT_COORD_WHILE_AIMING | `0x044c59b0` | `0x44e7950` | (CPed*, &coords, i32 cell 4, i32 cell 5, u8 cell 6 != 0) |
| TASK::TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD | `0x044c5f80` | `0x44e65e0` | not decoded (handler in disasm/motion.txt) |
| PED::FORCE_PED_MOTION_STATE | `0x04bca100` | `0x4bec560` | (CPed*, u32 cell 2, u32 cell 4, u8 cell 5 != 0) -> bool |
| TASK::TASK_JUMP | `0x044c6ef0` | `0x44e3330` | (&ScriptHandle ped) |
| TASK::TASK_CLIMB | `0x044c4720` | `0x44eb1d0` | not decoded |
| PED::SET_PED_MOVE_RATE_OVERRIDE | `0x04bd6370` | `0x4be35c0` | not decoded |
| VEHICLE::SET_VEHICLE_FORWARD_SPEED | `0x04a933c0` | `0x213b820` | not decoded |

"CPed*" means the handler resolves the ped handle with `0x526e340` (the ped check from
`../sync-state/NOTES.md`) before calling; "&ScriptHandle" means the impl takes the 16-byte handle itself.

```
==== SET_PED_DESIRED_MOVE_BLEND_RATIO @ 0x44c3900
0x044c3923: vmovss   xmm6, dword ptr [rax + 0x10]   ; arg cell 2: f32 move blend ratio
0x044c3943: call     0x526e340                      ; ped handle -> CPed*
0x044c394f: vmovaps  xmm1, xmm6
0x044c3953: call     0x44edb50                      ; impl(CPed*, f32)
==== _PED_GET_MOVE_BLEND_RATIO_FOR_SPEED @ 0x4bd3050
0x04bd3073: vmovss   xmm6, dword ptr [rax + 0x10]   ; arg cell 2: speed
0x04bd30a3: call     0x4be6210                      ; impl(CPed*, f32) -> f32 in xmm0
0x04bd30c4: vmovss   dword ptr [rax], xmm0          ; ctx->ret
==== _TASK_FORCE_SHOOT_AT_COORD_WHILE_AIMING @ 0x44c59b0
0x044c59cf: vmovups  xmm0, xmmword ptr [rax + 0x10] ; arg cells 2-3: target coords
0x044c5a0c: lea      rdx, [rsp + 0x40]
0x044c5a1c: call     0x44e7950                      ; impl(CPed*, &coords, cell 4, cell 5, cell 6 != 0)
```

---

## 5. What an in-game test would need

**T0 — confirm the verdict (optional, ~5 minutes; game under larp with the trainer):**
1. `netstat -ano -p udp` filtered by the larp process id: expect only the trainer's co-op port (8001 by
   default) — no game socket (none on 3074, the port larp hands out).
2. Read the byte at `base + 0x9a43970` (network state): expect anything but 2.
3. Call `NETWORK_IS_PLAYER_ACTIVE(1)` → false, `GET_PLAYER_PED(1)` → null handle,
   `NETWORK_GET_ENTITY_IS_NETWORKED(player ped)` → false.

**Building blocks for option (c)** (each on a spawned copy ped, game thread, trainer tick):
- M1 `_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED` for 1.5 / 3 / 6 m/s: values rising (≈1 walk, 2 run, 3 sprint
  in GTA V terms).
- M2 `TASK_GO_STRAIGHT_TO_COORD` to a point 20 m ahead, then `SET_PED_DESIRED_MOVE_BLEND_RATIO` 1 → 2 → 3
  every frame: the ped should change gait smoothly without restarting the task. Note which argument cells
  are speed / timeout / final heading / slide distance.
- M3 `SET_PED_DESIRED_HEADING` while moving: turns without stopping.
- M4 the whole loop against a recorded track of the local player (sender data fed back locally): compare
  feet sliding and lag with the current follow-offset copy.
- M5 `_TASK_FORCE_SHOOT_AT_COORD_WHILE_AIMING` with an armed copy: shots land at the coords; find what
  cells 4–6 mean (duration? firing pattern?).
- M6 `TASK_JUMP`, `TASK_CLIMB` near a wall, `FORCE_PED_MOTION_STATE` with the stance hashes.

---

## Files

- [`natives-net.json`](natives-net.json): the 128 network-flavoured natives (hash, name, handler).
- [`natives-motion.json`](natives-motion.json): the 23 movement natives considered for option (c).
- [`disasm/`](disasm/): `natives-stubs.txt`, `natives-players.txt`, `natives-other-real.txt`,
  `transport.txt`, `motion.txt` (whole functions), `natives-net-classified.tsv`,
  `natives-motion-classified.tsv`. Regenerate with
  `python -I tools/make_dumps.py "E:/Gta 6 xbox/re-tools/pylib" "<exe>" disasm` and
  `python -I tools/classify_natives.py "E:/Gta 6 xbox/re-tools/pylib" "<exe>" natives-net.json --out disasm/natives-net-classified.tsv`.

## Check

`cd menyoo-dx12-src && python -I docs/research/netcode/tools/check_notes.py` re-verifies against the exe:
the exe hash; every instruction quoted above (decoded at its RVA, and present in `disasm/`); every row of
the native table (self-hash, STUB/REAL, constant returned or impl called); the impl table; strings;
imports and their call sites; GUIDs; the log-channel counts; the larp.exe strings; and the identity of
every native in both JSON lists. Paths default to `E:/Gta 6 xbox/re-tools/pylib`, the exe above and
`G:/GTA 6 Xbox/LarpCity/bin/larp.exe` (`--larp <path>` to change).

## Sources

- VISE `profiles/natives.1.0.2.1.json`, `docs/re-deep/ecs-components-1.0.2.1.json`,
  `docs/architecture/gta6-scarlett-ecs-reference.md` (github `letilav0/VISE`): native names, ECS
  component catalogue. Every cited RVA was re-checked in our exe.
- larp source (github `larpcity/larp`, `crates/larp-hle/src/modules/net.rs`, `xnetworking.rs`) and the
  installed `G:\GTA 6 Xbox\LarpCity\bin\larp.exe`, `logs\play.log`.
- Trainer source (read only): `src/hook.rs` `issue_task_follow_offset_ex`, `resolve_local_net_player`;
  `src/trainer.rs` `find_local_net_player_in_pool`; installed `rvas.json`.
- GTA V behaviour quoted for comparison is public knowledge (FiveM / YimMenu / GTA V RE): network objects
  per entity, clones driven by synced movement data and a blender.
