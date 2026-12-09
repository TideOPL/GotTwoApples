//! Online co-op for Tide's Trainer (protocol v2, see `tides_coop_proto`).
//!
//! The trainer always plays on a `tides-server`: a dedicated one ("Join Server...", "Start Server
//! On This PC"), or one this game runs on a thread of its own ("Host in Your Game", through
//! `tides_server::start`), so hosting and the dedicated server behave exactly the same. The
//! trainer sends the player's state at the rate the server asks for (30 a second by default, 20
//! on an older server) and every car it simulates 20 times a second. Other players are drawn
//! where they are now: their newest state carried forward along its velocity
//! ([`interp::Track::dead_reckon`]); a server of this build passes each player's state on the
//! moment it arrives (`PLAYER_UPDATE`), besides its 20 Hz snapshots ([`PlayerTuning`] turns this
//! off). Cars and traffic are drawn a little in the past from the snapshots ([`interp`]), and the
//! trainer keeps track of which car is which and who simulates it ([`cars`]).
//!
//! - Nothing runs while co-op is off: one relaxed atomic load a frame.
//! - Packets are received on a small thread that stamps each one as it arrives, so the
//!   server-clock estimate is not thrown off by the game's frame rate. Everything else runs on the
//!   game's main tick, in [`tick_network_and_peers`].
//! - Events are written to TidesTrainer.log as "Co-op: ..." lines (never every frame); messages
//!   for the player come out of [`take_notices`] and are shown as toasts.
//! - Players near each other share traffic ([`traffic`]): the first one in an area owns it and
//!   reports it; the others hide theirs and show copies of the owner's ("Share Traffic").
//! - A server of another version (or packets that cannot be read as v2) ends the session with
//!   [`VERSION_MISMATCH_TEXT`].

pub mod cars;
pub mod interp;
pub mod loco;
pub mod police;
pub mod removal;
pub mod sync;
pub mod traffic;

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use tides_coop_proto::*;
use tides_coop_proto::client::{Client, ClientEvent, Closed, quat_from_heading};

use cars::{CarBook, LocalSeat};
use interp::Track;
use tides_coop_proto::seat::{SeatInput, SeatKeeper};

/// Co-op mode: off, hosting (a server in this game, joined), or joined to another server.
pub const COOP_MODE_OFF: u8 = 0;
pub const COOP_MODE_HOST: u8 = 1;
pub const COOP_MODE_CLIENT: u8 = 2;

/// What the player is told when the server runs another version.
pub const VERSION_MISMATCH_TEXT: &str = "The server runs a different Tide's Trainer version: everyone needs the same build";

/// How often the states of the cars this game simulates are sent (the player's own state goes at
/// [`Session::player_rate`]).
const SEND_EVERY: Duration = Duration::from_millis(1000 / TICK_RATE as u64);
/// The most players are drawn ahead of the estimated server clock to make up for the trip here
/// ([`PlayerTuning::ping_lead_pct`]).
const MAX_PING_LEAD_MS: f64 = 100.0;
/// A player missing from snapshots this long (server time) is gone.
const PLAYER_TIMEOUT_MS: f64 = 1000.0;
/// Players this trainer keeps track of at once.
const MAX_PLAYERS_SHOWN: usize = 31;

/// Writes one "Co-op: ..." line to TidesTrainer.log. Never call it every frame.
pub fn coop_log(msg: &str) {
    crate::larp_hold::log(&format!("Co-op: {msg}"));
}

/// The local player this frame, gathered by `hook.rs` while co-op is on.
#[derive(Clone, Debug, Default)]
pub struct LocalCoopFrame {
    pub ped_model: u64,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading_deg: f32,
    /// The car the player sits in (0 = on foot), and its model.
    pub vehicle: u64,
    pub vehicle_model: u64,
    /// The seat the trainer put the player in (F / pad Y by another player's car), while they
    /// are still in that car.
    pub seat: Option<u8>,
    /// The seat the game says the player sits in (0 = driver), when it could be read. With
    /// neither, the seat is worked out ([`tides_coop_proto::seat`]): a passenger stays one.
    pub game_seat: Option<u8>,
    pub weapon_hash: u32,
    pub weather_id: i32,
    pub hour: u8,
    pub minute: u8,
    /// What the player is doing, and how they and the car they drive look (`None` when not read).
    pub actions: ActionState,
    /// The player's health as the game has it (`None` when it could not be read).
    pub ped_status: Option<PedStatus>,
    pub ped_looks: Option<PedLooks>,
    pub veh_looks: Option<VehLooks>,
    /// States of the cars [`cars_to_report`] asked for: (entity, state, what was read from the
    /// game for it).
    pub car_states: Vec<(u64, VehicleState, VehStatus)>,
    /// The traffic [`traffic_scan_request`] asked for (owners): cars, and pedestrians when asked.
    pub traffic_seen: Option<(Vec<traffic::SeenCar>, Option<Vec<traffic::SeenPed>>)>,
    /// Police: the units this game's wanted level brought, when [`dispatch_scan_request`] asked
    /// (cars with a unit in them, units on foot).
    pub dispatch_seen: Option<(Vec<traffic::SeenCar>, Vec<traffic::SeenPed>)>,
    /// Kill / wreck events: this game's own people and cars near the player, when
    /// [`life_scan_request`] asked, and the player then (whose kill it is, [`police::by_player`]).
    pub life_seen: Option<(Vec<traffic::LifeSeen>, police::PlayerNow)>,
}

/// Another player as `hook.rs` should show them this frame.
#[derive(Clone, Debug)]
pub struct RemotePeerRenderState {
    /// Their player id on the server.
    pub peer_id: u32,
    pub name: String,
    pub ped_model: u64,
    pub interp_pos: [f32; 3],
    pub interp_heading_deg: f32,
    pub vel: [f32; 3],
    /// They jumped (a teleport) or just appeared: put them there rather than walking them.
    pub snapped: bool,
    pub spawned_ped_ptr: u64,
    /// Weapon in their hands (0 = none).
    pub weapon_hash: u32,
    /// They say they sit in a car (it may not be shown here).
    pub in_vehicle: bool,
    /// The car shown here that they sit in, and their seat (0 = driver).
    pub seat_in: Option<(u64, u8)>,
    pub actions: Option<ActionState>,
    /// Their health, when their build sends it.
    pub ped_status: Option<PedStatus>,
    pub ped_looks: Option<PedLooks>,
}

/// A car someone else simulates, to be moved to where it is this frame.
#[derive(Clone, Debug)]
pub struct CoopCarRender {
    pub vehicle_id: u16,
    pub model: u64,
    pub entity: u64,
    pub pos: [f32; 3],
    /// Rotation quaternion (x, y, z, w): heading, pitch and roll.
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    /// Put it there (it jumped, or just appeared) rather than driving it.
    pub snapped: bool,
    pub looks: Option<VehLooks>,
    /// [`vflag`] bits, engine health × 1000 and steering of the drawn state.
    pub flags: u8,
    pub health: i16,
    pub steering: i8,
    /// What its controller read from the game (None: an older build, set nothing from `flags`).
    pub status: Option<VehStatus>,
    /// Its driver's controls with its newest state, and that state's age (ms): None when nobody
    /// is at its wheel in its controller's game, or they run an older build
    /// ([`cars::inputs_wanted`] decides whether the copy is driven by them).
    pub inputs: Option<(VehInputs, f64)>,
    /// With `inputs`: where a copy driven by them should be now (its newest state carried along
    /// its velocity, [`interp::Track::now_target`]), pulled towards by velocity instead of `pos`.
    pub now: Option<VehicleState>,
}

/// A car that needs a copy in this game, and where to put it.
#[derive(Clone, Copy, Debug)]
pub struct CoopCarSpawn {
    pub vehicle_id: u16,
    pub model: u64,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
}

/// What `hook.rs` does this frame: show players and cars, spawn and remove entities, set the
/// clock and weather.
#[derive(Clone, Debug, Default)]
pub struct CoopTickActions {
    pub peers: Vec<RemotePeerRenderState>,
    pub cars: Vec<CoopCarRender>,
    pub spawn_cars: Vec<CoopCarSpawn>,
    pub despawn_entities: Vec<u64>,
    pub sync_clock: Option<(i32, i32)>,
    pub sync_weather: Option<i32>,
    pub traffic: TrafficActions,
}

/// Shared traffic this frame ([`traffic`]).
#[derive(Clone, Debug, Default)]
pub struct TrafficActions {
    /// Following someone: hide this game's own traffic (population held at 0).
    pub follower: bool,
    /// Remove this game's leftover traffic now (followers, twice a second).
    pub sweep: bool,
    /// Copies to move, and to spawn (pedestrians a few per tick; drivers for spawned cars).
    pub cars: Vec<traffic::CarDraw>,
    pub peds: Vec<traffic::PedDraw>,
    pub spawn_cars: Vec<traffic::Spawn>,
    pub spawn_peds: Vec<traffic::Spawn>,
    /// Drivers to put in spawned car copies: (car id, car entity, driver model).
    pub spawn_drivers: Vec<(u16, u64, u64)>,
    /// Models to load now for copies to come (further out than the shown ring, and drivers).
    pub preload: Vec<u64>,
    /// Copies can be hurt (hits are sent to their owner); otherwise they are damage-proof.
    pub damageable: bool,
    /// Owners: hits from followers to apply to this game's traffic.
    pub hit_orders: Vec<traffic::HitOrder>,
    /// Copies that are this game's own traffic from now on (give them their own life back).
    pub adopt: Vec<traffic::Adopted>,
    /// Your own traffic cars another player took: whoever the game sat in them goes.
    pub eject: Vec<u64>,
    /// Every copy entity and taken-over entity: never swept, never reported as own traffic.
    pub copies: Vec<u64>,
    pub adopted: Vec<traffic::Adopted>,
    /// Police: the server takes police sets and sharing is on, so this game's dispatched units
    /// go on their own path (left out of its traffic).
    pub police: bool,
    /// Kill / wreck events other players sent (who, what): kill or wreck this game's own nearest
    /// person / car of that model ([`traffic::life_match`]).
    pub life_orders: Vec<(u16, LifeEvent)>,
}

/// A name tag to draw above another player.
#[derive(Clone, Debug)]
pub struct CoopNametag {
    pub label: String,
    pub screen_x: f32,
    pub screen_y: f32,
    pub distance_m: f32,
    pub in_vehicle: bool,
}

/// What the Online menu shows.
#[derive(Clone, Debug, Default)]
pub struct CoopStatus {
    pub mode: u8,
    /// While hosting: the addresses friends join.
    pub bind_display: String,
    /// The server joined.
    pub remote_addr: String,
    /// While hosting: whether the router opened the port, and where friends outside join.
    pub host_hint: String,
    /// Other players shown (near you).
    pub peer_count: usize,
    pub tx_packets: u64,
    pub rx_packets: u64,
    pub loopback_active: bool,
    pub show_nametags: bool,
    pub sync_world: bool,
    pub empty_world: bool,
    /// The server's name (empty until it answers).
    pub server_name: String,
    pub server_players: u8,
    pub server_max_players: u8,
    /// Seconds since anything arrived from the server.
    pub host_silent_secs: u64,
    /// The server answered (until then: joining).
    pub joined: bool,
    pub player_id: u16,
    /// Cars your game simulates for everyone, and cars drawn for others.
    pub cars_controlled: usize,
    pub cars_shown: usize,
    /// Round trip to the server (ms), when measured: the best of the last 20 (the join, then
    /// every echo of the states of cars you simulate; the protocol has no ping of its own).
    pub ping_ms: Option<u32>,
    pub ping_samples: usize,
    /// Snapshots lost lately (percent).
    pub loss_pct: u8,
    /// How far in the past others are drawn (ms): cars, and players when they are not drawn now.
    pub render_delay_ms: u32,
    /// Players are drawn where they are now ([`PlayerTuning::dead_reckoning`]), this far ahead of
    /// the estimated server clock (ms) to make up for the trip.
    pub players_now: bool,
    pub player_lead_ms: u32,
    /// States a second this player sends, and whether the server passes them on at once.
    pub state_hz: u8,
    pub player_updates: bool,
    /// "Share Traffic", what this player is in it, whose traffic is shown, and the copies shown.
    pub share_traffic: bool,
    pub traffic_role: RoleKind,
    pub traffic_owner: u16,
    pub traffic_cars: usize,
    pub traffic_peds: usize,
}

#[derive(Clone, Copy, Debug)]
struct CachedCamera {
    valid: bool,
    pos: [f32; 3],
    right: [f32; 3],
    fwd: [f32; 3],
    up: [f32; 3],
    vfov_deg: f32,
}

/// Keeps this game's clock and weather with the server's without setting them again and again:
/// setting the clock is heavy for the game (it stutters). They are set when first joined, when
/// someone changes them (a jump between snapshots), and otherwise only if this game has drifted
/// well away, at most every two minutes.
#[derive(Clone, Debug, Default)]
struct WorldSync {
    last: Option<((u8, u8), i32)>,
    clock_at: Option<Instant>,
    weather_at: Option<Instant>,
}

impl WorldSync {
    /// The clock and weather to set now, if any, for the server's `w` and this game's own.
    fn apply(&mut self, w: World, local_clock: (u8, u8), local_weather: i32, now: Instant) -> (Option<(i32, i32)>, Option<i32>) {
        let clock = (w.hour, w.minute);
        let prev = self.last.replace((clock, w.weather));
        let due = |t: Option<Instant>| t.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(120));
        let jumped = prev.is_some_and(|(c, _)| clock_gap_minutes(c, clock) > 2);
        let drifted = clock_gap_minutes(local_clock, clock) > 10 && due(self.clock_at);
        let mut out = (None, None);
        if prev.is_none() || jumped || drifted {
            self.clock_at = Some(now);
            out.0 = Some((i32::from(w.hour), i32::from(w.minute)));
        }
        if w.weather >= 0 {
            let changed = prev.is_none_or(|(_, pw)| pw != w.weather);
            let drifted = local_weather != w.weather && due(self.weather_at);
            if changed || drifted {
                self.weather_at = Some(now);
                out.1 = Some(w.weather);
            }
        }
        out
    }
}

/// Another player, as the snapshots tell it.
struct RemotePlayer {
    id: u16,
    name: String,
    /// The seq of the newest state taken in.
    seq: Option<u16>,
    track: Track<PlayerState>,
    latest: PlayerState,
    /// What was drawn last (name tags, "Teleport to Peer").
    drawn: PlayerState,
    /// Server time of the newest snapshot they were in.
    last_ms: f64,
    ped_ptr: u64,
    actions: Option<ActionState>,
    ped_status: Option<PedStatus>,
    ped_looks: Option<PedLooks>,
}

impl RemotePlayer {
    /// Takes their state `seq` (from a snapshot or a player update, stamped `server_ms`) and what
    /// came with it. A state older than one taken already is left out, with its records (a
    /// snapshot can arrive after the update that passed on a newer state): the actions' counters
    /// never go back. The same state again still brings its records (snapshots carry the looks).
    fn take_state(&mut self, seq: u16, state: &PlayerState, ext: &[u8], server_ms: f64, clock_now: Option<f64>) {
        if self.seq.is_some_and(|s| s != seq && !seq_newer(seq, s)) {
            return;
        }
        if self.seq != Some(seq) {
            self.track.push(server_ms, *state, clock_now);
            self.seq = Some(seq);
            self.latest = *state;
        }
        if let Some(a) = ext::find(ext, ext::TAG_ACTIONS).and_then(ActionState::from_bytes) {
            self.actions = Some(a);
        }
        if let Some(h) = ext::find(ext, ext::TAG_PED_STATUS).and_then(PedStatus::from_bytes) {
            self.ped_status = Some(h);
        }
        if let Some(l) = ext::find(ext, ext::TAG_PED_LOOKS).and_then(PedLooks::from_bytes) {
            self.ped_looks = Some(l);
        }
    }
}

/// Why a session ended.
enum End {
    Closed(Closed),
    /// Packets from the server that cannot be read as this protocol version.
    Undecodable,
}

/// One connection to a server.
struct Session {
    sock: UdpSocket,
    server: SocketAddr,
    rx: Receiver<(Instant, SocketAddr, Vec<u8>)>,
    rx_stop: Arc<AtomicBool>,
    client: Client,
    players: Vec<RemotePlayer>,
    book: CarBook,
    world: WorldSync,
    /// When the cars' states were last sent (20 Hz), and when the player's own state is due next.
    last_tx: Option<Instant>,
    next_state: Option<Instant>,
    /// Player updates taken in (other players' states passed on at once) and own states sent.
    updates_rx: u64,
    states_tx: u64,
    looks_sent: Option<(u32, Instant)>,
    /// Packets in a row from the server that could not be read.
    malformed: u32,
    last_hello_tx: Option<Instant>,
    /// Recent round trips (ms) and the car states sent, to match their echo in snapshots.
    rtt: VecDeque<u32>,
    sent_vehicle: VecDeque<(u16, u16, Instant)>,
    newest_ms: f64,
    last_tick: Option<u32>,
    ticks_seen: u32,
    ticks_expected: u32,
    loss_pct: u8,
    render_delay_ms: u32,
    last_rx: Instant,
    started: Instant,
    /// Where the local player sits, kept from tick to tick.
    seat_keeper: SeatKeeper,
    /// Seat lines logged in the current 10 s, and how many were left out.
    seat_log: (Instant, u32, u32),
    traffic: traffic::TrafficBook,
    /// Own traffic cars someone took, waiting for the co-op car to show up: (entity, driver,
    /// vehicle id, since).
    traffic_taken: Vec<(u64, u64, u16, Instant)>,
    /// Kill / wreck events, ours and other players'.
    life: traffic::LifeBook,
    life_said: (Option<Instant>, u32),
}

/// Seat lines ("you sit in car #N ...") logged at most this many times per 10 s.
const SEAT_LOG_MAX: u32 = 6;

impl Drop for Session {
    fn drop(&mut self) {
        self.rx_stop.store(true, Ordering::Relaxed);
    }
}

struct LoopbackHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct CoopRuntime {
    mode: u8,
    player_name: String,
    bind_display: String,
    remote_display: String,
    session: Option<Session>,
    host: Option<tides_server::ServerHandle>,
    loopback: Option<LoopbackHandle>,
    /// Entities of an earlier session still to be removed on the main thread.
    deferred_despawn: Vec<u64>,
    server_name: String,
    server_info: ServerInfo,
}

impl CoopRuntime {
    const fn new() -> Self {
        Self {
            mode: COOP_MODE_OFF,
            player_name: String::new(),
            bind_display: String::new(),
            remote_display: String::new(),
            session: None,
            host: None,
            loopback: None,
            deferred_despawn: Vec::new(),
            server_name: String::new(),
            server_info: ServerInfo { players: 0, max_players: 0 },
        }
    }
}

/// Messages for the player (kicked, server stopped), collected by the menu with [`take_notices`].
static COOP_NOTICES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static COOP_NOTICE_PENDING: AtomicBool = AtomicBool::new(false);

fn push_notice(msg: &str) {
    let mut n = COOP_NOTICES.lock().unwrap_or_else(|e| e.into_inner());
    if n.len() < 8 {
        n.push(msg.to_owned());
    }
    COOP_NOTICE_PENDING.store(true, Ordering::Release);
}

/// Whether a message is waiting (so the overlay wakes up to show it with the menu closed).
pub fn has_notices() -> bool {
    COOP_NOTICE_PENDING.load(Ordering::Acquire)
}

/// Takes the messages waiting for the player (shown as toasts by the menu).
pub fn take_notices() -> Vec<String> {
    if !has_notices() {
        return Vec::new();
    }
    COOP_NOTICE_PENDING.store(false, Ordering::Release);
    std::mem::take(&mut *COOP_NOTICES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Starts `tides-server.exe` from `dir` in its own minimised window, listening on `port`.
/// Returns `Ok(false)` without starting another if something already uses that port (most likely a
/// server started earlier), so the caller can just join it.
pub fn start_local_server(dir: &std::path::Path, port: u16) -> Result<bool, String> {
    if UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).is_err() {
        return Ok(false);
    }
    let exe = dir.join("tides-server.exe");
    if !exe.is_file() {
        return Err(format!("tides-server.exe is not in {}", dir.display()));
    }
    #[cfg(windows)]
    {
        spawn_detached_server(&exe, dir, port)?;
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        Err("Starting the server from the game needs Windows".to_owned())
    }
}

/// Starts the server in a console of its own, minimised and without taking focus from the game.
/// It inherits NO handles: larp's launcher points the game's stdout/stderr at logs\play.log, and a
/// server that inherited them (as `cmd /c start` did) kept play.log open after the game exited.
#[cfg(windows)]
fn spawn_detached_server(exe: &std::path::Path, dir: &std::path::Path, port: u16) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, CREATE_NEW_CONSOLE, CREATE_NEW_PROCESS_GROUP, PROCESS_INFORMATION, STARTF_USESHOWWINDOW,
        STARTUPINFOW,
    };
    const SW_SHOWMINNOACTIVE: u16 = 7;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let app = wide(exe.as_os_str());
    let mut cmdline = wide(std::ffi::OsStr::new(&format!("\"{}\" --port {port}", exe.display())));
    let cwd = wide(dir.as_os_str());
    let title = wide(std::ffi::OsStr::new("Tide's Server"));
    // SAFETY: plain Win32 call; every pointer is a NUL-terminated buffer that outlives the call.
    unsafe {
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.dwFlags = STARTF_USESHOWWINDOW;
        si.wShowWindow = SW_SHOWMINNOACTIVE;
        si.lpTitle = title.as_ptr() as *mut u16;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessW(
            app.as_ptr(),
            cmdline.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0, // bInheritHandles = FALSE: nothing of the game's (play.log) goes to the server
            CREATE_NEW_CONSOLE | CREATE_NEW_PROCESS_GROUP,
            std::ptr::null(),
            cwd.as_ptr(),
            &si,
            &mut pi,
        );
        if ok == 0 {
            return Err(format!("Could not start tides-server.exe: {}", std::io::Error::last_os_error()));
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }
    Ok(())
}

static COOP_ACTIVE: AtomicBool = AtomicBool::new(false);
static COOP_MODE: AtomicU8 = AtomicU8::new(COOP_MODE_OFF);
static COOP_SHOW_NAMETAGS: AtomicBool = AtomicBool::new(true);
static COOP_SYNC_WORLD: AtomicBool = AtomicBool::new(true);
static COOP_EMPTY_WORLD: AtomicBool = AtomicBool::new(false);
static COOP_SHARE_TRAFFIC: AtomicBool = AtomicBool::new(true);
/// Population value written into traffic copies (0 = keep the spawn's), and the population values
/// never shared (bit mask), from the config.
static TRAFFIC_COPY_POP: AtomicU8 = AtomicU8::new(0);
static TRAFFIC_SKIP_POP: AtomicU16 = AtomicU16::new(1 << 8);
static TRAFFIC_TUNING: Mutex<traffic::Settings> = Mutex::new(traffic::Settings {
    radius_m: 320.0,
    show_cars_m: 260.0,
    show_peds_m: 150.0,
    cars: tides_coop_proto::traffic::DEFAULT_CARS,
    peds: tides_coop_proto::traffic::DEFAULT_PEDS,
    set_hz: 10,
    update_hz: 20,
    near_m: 150.0,
    grace_ms: 1500,
    hits: true,
    fade_ms: traffic::DEFAULT_FADE_MS,
});
/// Entities a session took over as its own traffic and left behind when it ended: removed by
/// `hook.rs` once they are far ([`traffic::ADOPTED_DROP_M`]).
static TRAFFIC_LEFT: Mutex<Vec<traffic::Adopted>> = Mutex::new(Vec::new());
/// Traffic entities to remove, drivers before their cars: `hook.rs` takes a few a tick (the game
/// deletes through a ring buffer that must not overflow).
static TRAFFIC_DESTROY: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static TRAFFIC_WORK: AtomicBool = AtomicBool::new(false);

pub fn traffic_destroy_later(ents: impl IntoIterator<Item = u64>) {
    let mut q = TRAFFIC_DESTROY.lock().unwrap_or_else(|e| e.into_inner());
    for e in ents {
        if e != 0 && !q.contains(&e) {
            q.push(e);
        }
    }
    if !q.is_empty() {
        TRAFFIC_WORK.store(true, Ordering::Release);
    }
}

/// Up to `max` traffic entities to remove now, in order.
pub fn take_traffic_destroys(max: usize) -> Vec<u64> {
    let mut q = TRAFFIC_DESTROY.lock().unwrap_or_else(|e| e.into_inner());
    let n = q.len().min(max);
    let out: Vec<u64> = q.drain(..n).collect();
    let left = !q.is_empty() || !TRAFFIC_LEFT.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
    TRAFFIC_WORK.store(left, Ordering::Release);
    out
}

/// Traffic work outside a session: entities still to remove, or taken-over ones left behind.
pub fn traffic_work_pending() -> bool {
    TRAFFIC_WORK.load(Ordering::Acquire)
}
static COOP_LOOPBACK_ON: AtomicBool = AtomicBool::new(false);
static COOP_TX_PACKETS: AtomicU64 = AtomicU64::new(0);
static COOP_RX_PACKETS: AtomicU64 = AtomicU64::new(0);

static COOP_RUNTIME: Mutex<CoopRuntime> = Mutex::new(CoopRuntime::new());
static COOP_CAM_CACHE: Mutex<CachedCamera> = Mutex::new(CachedCamera {
    valid: false,
    pos: [0.0; 3],
    right: [1.0, 0.0, 0.0],
    fwd: [0.0, 1.0, 0.0],
    up: [0.0, 0.0, 1.0],
    vfov_deg: 60.0,
});

fn runtime() -> std::sync::MutexGuard<'static, CoopRuntime> {
    COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner())
}

/// True while hosting or joined (or joining): the only check made every frame when co-op is off.
#[inline]
pub fn is_active() -> bool {
    COOP_ACTIVE.load(Ordering::Relaxed)
}

/// Whether `render.rs` should project name tags.
#[inline]
pub fn should_draw_nametags() -> bool {
    COOP_ACTIVE.load(Ordering::Relaxed) && COOP_SHOW_NAMETAGS.load(Ordering::Relaxed)
}

pub fn set_show_nametags(on: bool) {
    COOP_SHOW_NAMETAGS.store(on, Ordering::Relaxed);
}

pub fn set_sync_world(on: bool) {
    COOP_SYNC_WORLD.store(on, Ordering::Relaxed);
}

pub fn set_empty_world(on: bool) {
    COOP_EMPTY_WORLD.store(on, Ordering::Relaxed);
}

/// "Share Traffic": players near each other see the same traffic (default on). Takes effect with
/// the next state sent (the server regroups).
pub fn set_share_traffic(on: bool) {
    COOP_SHARE_TRAFFIC.store(on, Ordering::Relaxed);
}

pub fn share_traffic() -> bool {
    COOP_SHARE_TRAFFIC.load(Ordering::Relaxed)
}

/// The traffic settings from the config: "Share Traffic", the population value written into
/// copies (0 = keep the spawn's own) and the values never shared (bit mask).
pub fn set_traffic_settings(share: bool, copy_pop: u8, skip_pop: u16) {
    COOP_SHARE_TRAFFIC.store(share, Ordering::Relaxed);
    TRAFFIC_COPY_POP.store(copy_pop.min(15), Ordering::Relaxed);
    TRAFFIC_SKIP_POP.store(skip_pop, Ordering::Relaxed);
}

/// How other players are drawn, and how often this player's state is sent (`[coop] player_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayerTuning {
    /// Draw other players where they are now: their newest state carried forward along its
    /// velocity ([`interp::Track::dead_reckon`]). Off: drawn about 100 ms in the past, between
    /// two states, as cars are.
    pub dead_reckoning: bool,
    /// The most a newest state is carried forward (ms, at most 500); past it, they stand still.
    pub predict_ms: u16,
    /// How quickly a prediction that turned out wrong is put right (ms, at most 1000; 0 = jump).
    pub blend_ms: u16,
    /// Share of the round trip to the server added to how far ahead players are drawn (percent,
    /// at most 100): the server clock as estimated here runs behind by the trip from the server,
    /// and a state took the trip from its player to get there. At most [`MAX_PING_LEAD_MS`].
    pub ping_lead_pct: u8,
    /// States a second this player sends: 0 = the rate the server asks for (30 by default, 20 on
    /// an older server), else 10 to 60.
    pub send_hz: u8,
}

impl PlayerTuning {
    pub const DEFAULT: Self = Self {
        dead_reckoning: true,
        predict_ms: interp::MAX_PREDICT_MS as u16,
        blend_ms: interp::BLEND_MS as u16,
        ping_lead_pct: 100,
        send_hz: 0,
    };

    /// The same with every value in its range.
    pub fn clamped(self) -> Self {
        Self {
            predict_ms: self.predict_ms.min(500),
            blend_ms: self.blend_ms.min(1000),
            ping_lead_pct: self.ping_lead_pct.min(100),
            send_hz: if self.send_hz == 0 { 0 } else { self.send_hz.clamp(10, MAX_PLAYER_RATE) },
            ..self
        }
    }

    pub fn prediction(&self) -> interp::Prediction {
        interp::Prediction { max_ms: f64::from(self.predict_ms), blend_ms: f64::from(self.blend_ms), snap_m: interp::SNAP_ERROR_M }
    }

    /// How far ahead of the estimated server clock players are drawn (ms), for a ping.
    pub fn lead_ms(&self, ping_ms: Option<u32>) -> f64 {
        ping_ms.map_or(0.0, |p| f64::from(p) * f64::from(self.ping_lead_pct) / 100.0).min(MAX_PING_LEAD_MS)
    }
}

impl Default for PlayerTuning {
    fn default() -> Self {
        Self::DEFAULT
    }
}

static PLAYER_TUNING: Mutex<PlayerTuning> = Mutex::new(PlayerTuning::DEFAULT);

/// How other players are drawn and how often this player's state is sent, from the config
/// (`[coop] player_dead_reckoning`, `player_predict_ms`, `player_blend_ms`, `player_ping_lead`,
/// `player_send_hz`). Takes effect on the next frame.
pub fn set_player_tuning(t: PlayerTuning) {
    *PLAYER_TUNING.lock().unwrap_or_else(|e| e.into_inner()) = t.clamped();
}

pub fn player_tuning() -> PlayerTuning {
    *PLAYER_TUNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// When a state sent at `hz` a second is due next, after one went out at `now` (`due` was when it
/// was due): a fixed schedule, so the rate holds on average whatever the frame rate, never
/// catching up a burst after a stall.
fn next_due(due: Option<Instant>, now: Instant, hz: u8) -> Instant {
    let every = Duration::from_secs_f64(1.0 / f64::from(hz.max(1)));
    let next = due.unwrap_or(now) + every;
    if next <= now { now + every } else { next }
}

/// The traffic tuning from the config (`[coop] traffic_*`): ranges, caps, rates, grace, hits.
pub fn set_traffic_tuning(t: traffic::Settings) {
    *TRAFFIC_TUNING.lock().unwrap_or_else(|e| e.into_inner()) = t.clamped();
}

pub fn traffic_tuning() -> traffic::Settings {
    *TRAFFIC_TUNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// What is shared with friends besides traffic (`[coop] wanted_share_m`, `life_events`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShareTuning {
    /// A friend within this (m) with more stars raises yours to theirs (0 = off,
    /// [`police::WantedCopy`]).
    pub wanted_m: u16,
    /// Tell your kills and wrecks of your own people and cars to the players near, and take
    /// theirs ([`traffic::LifeBook`]), where traffic is not shared.
    pub life_events: bool,
}

impl ShareTuning {
    pub const DEFAULT: Self = Self { wanted_m: police::DEFAULT_WANTED_SHARE_M, life_events: true };
    /// The furthest a friend's stars are copied from (m).
    pub const MAX_WANTED_M: u16 = 1000;

    pub fn clamped(self) -> Self {
        Self { wanted_m: self.wanted_m.min(Self::MAX_WANTED_M), ..self }
    }
}

static SHARE_TUNING: Mutex<ShareTuning> = Mutex::new(ShareTuning::DEFAULT);

/// From the config; takes effect on the next frame.
pub fn set_share_tuning(t: ShareTuning) {
    *SHARE_TUNING.lock().unwrap_or_else(|e| e.into_inner()) = t.clamped();
}

pub fn share_tuning() -> ShareTuning {
    *SHARE_TUNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The population value to write into traffic copies (0 = keep the spawn's).
pub fn traffic_copy_pop() -> u8 {
    TRAFFIC_COPY_POP.load(Ordering::Relaxed)
}

/// Population values never shared as traffic (bit n = internal value n).
pub fn traffic_skip_pop() -> u16 {
    TRAFFIC_SKIP_POP.load(Ordering::Relaxed)
}

pub fn status() -> CoopStatus {
    let rt = runtime();
    let s = rt.session.as_ref();
    CoopStatus {
        mode: rt.mode,
        bind_display: rt.bind_display.clone(),
        remote_addr: rt.remote_display.clone(),
        host_hint: rt.host.as_ref().map(tides_server::ServerHandle::join_hint).unwrap_or_default(),
        peer_count: s.map_or(0, |s| s.players.len()),
        tx_packets: COOP_TX_PACKETS.load(Ordering::Relaxed),
        rx_packets: COOP_RX_PACKETS.load(Ordering::Relaxed),
        loopback_active: COOP_LOOPBACK_ON.load(Ordering::Relaxed),
        show_nametags: COOP_SHOW_NAMETAGS.load(Ordering::Relaxed),
        sync_world: COOP_SYNC_WORLD.load(Ordering::Relaxed),
        empty_world: COOP_EMPTY_WORLD.load(Ordering::Relaxed),
        server_name: rt.server_name.clone(),
        server_players: rt.server_info.players,
        server_max_players: rt.server_info.max_players,
        host_silent_secs: s.map_or(0, |s| s.last_rx.elapsed().as_secs()),
        joined: s.is_some_and(|s| s.client.is_joined()),
        player_id: s.and_then(|s| s.client.player_id()).unwrap_or(0),
        cars_controlled: s.map_or(0, |s| s.book.controlled()),
        cars_shown: s.map_or(0, |s| s.book.drawn()),
        ping_ms: s.and_then(|s| s.rtt.iter().min().copied()),
        ping_samples: s.map_or(0, |s| s.rtt.len()),
        loss_pct: s.map_or(0, |s| s.loss_pct),
        render_delay_ms: s.map_or(0, |s| s.render_delay_ms),
        players_now: player_tuning().dead_reckoning,
        player_lead_ms: player_tuning().lead_ms(s.and_then(|s| s.rtt.iter().min().copied())).round() as u32,
        state_hz: s.filter(|s| s.client.is_joined()).map_or(0, Session::player_rate),
        player_updates: s.is_some_and(|s| s.client.player_updates()),
        share_traffic: COOP_SHARE_TRAFFIC.load(Ordering::Relaxed),
        traffic_role: s.map_or(RoleKind::Solo, |s| s.traffic.role.role),
        traffic_owner: s.map_or(0, |s| s.traffic.role.owner),
        traffic_cars: s.map_or(0, |s| s.traffic.cars.iter().filter(|c| c.entity != 0).count()),
        traffic_peds: s.map_or(0, |s| s.traffic.peds.iter().filter(|p| p.entity != 0).count()),
    }
}

/// What the traffic status line says: "own", "owner (shown to N)", "showing #N's: C cars, P people".
pub fn traffic_line(st: &CoopStatus) -> String {
    if !st.share_traffic {
        return "off".to_owned();
    }
    match st.traffic_role {
        RoleKind::Solo => "your own (nobody near)".to_owned(),
        RoleKind::Owner => "yours, shared with players near you".to_owned(),
        RoleKind::Follower => format!("player #{}'s: {} cars, {} people shown", st.traffic_owner, st.traffic_cars, st.traffic_peds),
    }
}

/// One line for the log and the menu: who, how many, how well.
pub fn status_line(st: &CoopStatus) -> String {
    let mut s = format!(
        "{} {}/{} players, {} shown, cars: {} yours, {} drawn",
        if st.server_name.is_empty() { st.remote_addr.as_str() } else { st.server_name.as_str() },
        st.server_players,
        st.server_max_players,
        st.peer_count,
        st.cars_controlled,
        st.cars_shown
    );
    if let Some(p) = st.ping_ms {
        s.push_str(&format!(", ping {p} ms"));
    }
    let players = if st.players_now { format!("players drawn now (+{} ms), cars", st.player_lead_ms) } else { "players and cars".to_owned() };
    s.push_str(&format!(
        ", lost {}%, {players} drawn {} ms behind, {} states/s{}, sent {} received {}, traffic {}",
        st.loss_pct,
        st.render_delay_ms,
        st.state_hz,
        if st.player_updates { " passed on at once" } else { "" },
        st.tx_packets,
        st.rx_packets,
        traffic_line(st)
    ));
    s
}

fn clean_name(name: &str, fallback: &str) -> String {
    let n: String = name.trim().chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(12).collect();
    if n.trim().is_empty() { fallback.to_owned() } else { n.trim().to_owned() }
}

/// Starts receiving on a copy of `sock`: every datagram, stamped as it arrives, goes into the
/// returned channel until the flag is set.
fn spawn_receiver(sock: &UdpSocket) -> Result<(Receiver<(Instant, SocketAddr, Vec<u8>)>, Arc<AtomicBool>), String> {
    let s = sock.try_clone().map_err(|e| format!("UDP socket: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(100)));
    let (tx, rx) = sync_channel(1024);
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::Builder::new()
        .name("tides-coop-rx".into())
        .spawn(move || {
            let mut buf = vec![0u8; COOP_MAX_PACKET + 1];
            while !flag.load(Ordering::Relaxed) {
                match s.recv_from(&mut buf) {
                    Ok((n, src)) if (HEADER_SIZE..=COOP_MAX_PACKET).contains(&n) => {
                        if let Err(TrySendError::Disconnected(_)) = tx.try_send((Instant::now(), src, buf[..n].to_vec())) {
                            break;
                        }
                    }
                    // Timeouts, and Windows reporting an earlier send to a closed port: carry on.
                    _ => {}
                }
            }
        })
        .map_err(|e| format!("receiving thread: {e}"))?;
    Ok((rx, stop))
}

fn same_endpoint(a: SocketAddr, b: SocketAddr) -> bool {
    let canon = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    a.port() == b.port() && canon(a.ip()) == canon(b.ip())
}

impl Session {
    fn new(sock: UdpSocket, server: SocketAddr, name: &str) -> Result<Self, String> {
        let (rx, rx_stop) = spawn_receiver(&sock)?;
        let now = Instant::now();
        Ok(Self {
            sock,
            server,
            rx,
            rx_stop,
            client: Client::new(name, now),
            players: Vec::new(),
            book: CarBook::new(0),
            world: WorldSync::default(),
            last_tx: None,
            next_state: None,
            updates_rx: 0,
            states_tx: 0,
            looks_sent: None,
            malformed: 0,
            last_hello_tx: None,
            rtt: VecDeque::new(),
            sent_vehicle: VecDeque::new(),
            newest_ms: 0.0,
            last_tick: None,
            ticks_seen: 0,
            ticks_expected: 0,
            loss_pct: 0,
            render_delay_ms: 0,
            last_rx: now,
            started: now,
            seat_keeper: SeatKeeper::default(),
            seat_log: (now, 0, 0),
            traffic: traffic::TrafficBook::default(),
            traffic_taken: Vec::new(),
            life: traffic::LifeBook::default(),
            life_said: (None, 0),
        })
    }

    fn send(&self, bytes: &[u8]) {
        if self.sock.send_to(bytes, self.server).is_ok() {
            COOP_TX_PACKETS.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn send_due(&self, now: Instant) -> bool {
        self.client.is_joined() && self.last_tx.is_none_or(|t| now.duration_since(t) >= SEND_EVERY)
    }

    /// States a second the player's own state is sent: [`PlayerTuning::send_hz`], else the rate
    /// the server asks for (20, its tick rate, when it is an older one).
    fn player_rate(&self) -> u8 {
        match player_tuning().send_hz {
            0 => self.client.player_rate(),
            hz => hz.clamp(10, MAX_PLAYER_RATE),
        }
    }

    fn state_due(&self, now: Instant) -> bool {
        self.client.is_joined() && self.next_state.is_none_or(|t| now >= t)
    }

    /// Receives, sends and works out what to draw. Returns why the session ended, if it did.
    fn pump(&mut self, now: Instant, local: &LocalCoopFrame, sync_world: bool, out: &mut CoopTickActions, view: &mut (String, ServerInfo)) -> Option<End> {
        for _ in 0..512 {
            let Ok((at, src, buf)) = self.rx.try_recv() else { break };
            if !same_endpoint(src, self.server) {
                continue;
            }
            COOP_RX_PACKETS.fetch_add(1, Ordering::Relaxed);
            self.last_rx = at;
            match self.client.receive(&buf, at) {
                Some(ev) => {
                    self.malformed = 0;
                    if let Some(end) = self.on_event(ev, at, local, sync_world, out, view) {
                        return Some(end);
                    }
                }
                None => {
                    let bad = peek_version(&buf) == Some(COOP_PROTO_VER) && matches!(Packet::decode(&buf), Err(DecodeError::Malformed));
                    if bad {
                        self.malformed += 1;
                        // Before joining, a few are enough; once joined, only a long run of them
                        // (a damaged packet now and then is not a different build).
                        let limit = if self.client.is_joined() { 40 } else { 3 };
                        if self.malformed >= limit {
                            return Some(End::Undecodable);
                        }
                    } else {
                        self.malformed = 0;
                    }
                }
            }
        }
        if let Some(ClientEvent::Closed(c)) = self.client.poll(now) {
            return Some(End::Closed(c));
        }
        let joining = !self.client.is_joined();
        for b in self.client.take_outgoing() {
            self.send(&b);
            if joining {
                self.last_hello_tx = Some(now);
            }
        }
        if joining {
            return None;
        }
        out.despawn_entities.extend(self.book.drop_missing());
        self.book.set_local_pos(local.pos);
        out.despawn_entities.extend(self.book.drop_far());
        self.drop_missing_players(out);
        self.hand_traffic_to_cars(now, out);
        let clock_now = self.client.clock.now(now).map(|v| v as f64);
        let (state_due, cars_due) = (self.state_due(now), self.send_due(now));
        if state_due || cars_due {
            if state_due {
                self.next_state = Some(next_due(self.next_state, now, self.player_rate()));
            }
            if cars_due {
                self.last_tx = Some(now);
            }
            self.send_states(now, clock_now, local, state_due, cars_due);
        }
        self.traffic.settings = traffic_tuning();
        if let Some((cars, peds)) = &local.traffic_seen {
            let mut points = vec![local.pos];
            points.extend(self.group_points());
            if !self.traffic.role.round2 {
                // An older server: one whole list (16 cars, 12 people at most).
                let (cars, peds) = self.traffic.build_report(cars, peds.as_deref(), &points, now);
                if let Some(b) = self.client.traffic_report(&cars, peds.as_deref()) {
                    self.send(&b);
                }
            } else if peds.is_some() {
                // A whole set (cars and people), in as many packets as it takes.
                let (cars, peds) = self.traffic.build_report(cars, peds.as_deref(), &points, now);
                for b in self.client.traffic_report_set(&cars, peds.as_deref()) {
                    self.send(&b);
                }
            } else {
                // Between sets: the cars near the group that moved.
                let cars = self.traffic.build_update(cars, &points, now);
                if !cars.is_empty()
                    && let Some(b) = self.client.traffic_update(&cars, None)
                {
                    self.send(&b);
                }
            }
        }
        if let Some((cars, peds)) = &local.dispatch_seen
            && let Some((cars, peds)) = self.traffic.build_dispatch(cars, peds, local.pos, now)
        {
            // Police: your units, in as many packets as it takes (empty sets for a moment after
            // the last one went, so the others' copies go at once).
            for b in self.client.dispatch_report_set(&cars, &peds) {
                self.send(&b);
            }
        }
        self.life_frame(now, local);
        if self.traffic.hits_on() {
            let hits = self.traffic.take_hits(now);
            if !hits.is_empty()
                && let Some(b) = self.client.traffic_hits(&hits)
            {
                self.send(&b);
            }
        }
        for l in self.book.take_log() {
            coop_log(&l);
        }
        for l in self.traffic.take_log() {
            coop_log(&l);
        }
        if let Some(cn) = clock_now {
            self.render(cn, out);
        }
        self.traffic_frame(now, local, out);
        None
    }

    fn on_event(&mut self, ev: ClientEvent, at: Instant, local: &LocalCoopFrame, sync_world: bool, out: &mut CoopTickActions, view: &mut (String, ServerInfo)) -> Option<End> {
        match ev {
            ClientEvent::Joined(w) => {
                self.book = CarBook::new(w.player_id);
                if let Some(t) = self.last_hello_tx {
                    self.rtt.push_back(at.saturating_duration_since(t).as_millis() as u32);
                }
                *view = (w.server_name.clone(), w.info);
                coop_log(&format!(
                    "joined '{}' at {} as player #{} (co-op v{COOP_PROTO_VER}, {} Hz, stream radius {} m, {}/{} players, answered in {} ms)",
                    w.server_name,
                    self.server,
                    w.player_id,
                    w.tick_rate,
                    w.stream_radius,
                    w.info.players,
                    w.info.max_players,
                    at.saturating_duration_since(self.started).as_millis()
                ));
                push_notice(&format!("Joined {} ({}/{} players)", w.server_name, w.info.players, w.info.max_players));
                None
            }
            ClientEvent::Closed(c) => Some(End::Closed(c)),
            ClientEvent::Assigned { local_id, vehicle_id } => {
                out.despawn_entities.extend(self.book.on_assign(local_id, vehicle_id));
                None
            }
            ClientEvent::Snapshot(s) => {
                self.on_snapshot(s, at, local, sync_world, out, view);
                None
            }
            ClientEvent::PlayerUpdate(u) => {
                let server_ms = self.client.clock.unwrap(u.server_time) as f64;
                let clock_now = self.client.clock.now(at).map(|v| v as f64);
                self.on_player_update(&u, server_ms, clock_now);
                None
            }
            ClientEvent::TrafficRole(r) => {
                let ch = self.traffic.on_role(r);
                traffic_destroy_later(ch.destroy);
                out.traffic.adopt.extend(ch.adopt);
                for ((entity, driver), vid) in self.traffic.taken_own_cars() {
                    self.traffic_taken.push((entity, driver, vid, at));
                }
                None
            }
            ClientEvent::Traffic(m) => {
                let server_ms = self.client.clock.unwrap(m.server_time) as f64;
                let clock_now = self.client.clock.now(at).map(|v| v as f64);
                traffic_destroy_later(self.traffic.on_msg(&m, server_ms, clock_now));
                None
            }
            ClientEvent::TrafficHits(h) => {
                out.traffic.hit_orders.extend(self.traffic.on_hits(&h));
                None
            }
            ClientEvent::Dispatch(m) => {
                let server_ms = self.client.clock.unwrap(m.server_time) as f64;
                let clock_now = self.client.clock.now(at).map(|v| v as f64);
                traffic_destroy_later(self.traffic.on_dispatch(&m, server_ms, clock_now, at));
                None
            }
            ClientEvent::Life(l) => {
                let shared = self.shares_traffic_with(l.from);
                let taken = self.life.accept(l.from, &l.events, shared, at);
                if shared && !l.events.is_empty() {
                    self.say_life(at, &format!("life: {} kill / wreck event(s) from player #{} left alone: you share traffic with them, so their kills reach you as traffic", l.events.len(), l.from));
                }
                out.traffic.life_orders.extend(taken.into_iter().map(|e| (l.from, e)));
                None
            }
        }
    }

    /// The other players of our traffic group, where they are (an owner's traffic is nearest to
    /// the nearest of them first).
    fn group_points(&self) -> Vec<[f32; 3]> {
        self.traffic.role.members.iter().filter_map(|m| self.players.iter().find(|p| p.id == *m).map(|p| p.latest.pos)).collect()
    }

    /// We share traffic with player `id` (we own or follow, and they are of the group): their
    /// kills of their traffic reach us as traffic.
    fn shares_traffic_with(&self, id: u16) -> bool {
        let r = &self.traffic.role;
        share_traffic() && matches!(r.role, RoleKind::Owner | RoleKind::Follower) && (r.owner == id || r.members.contains(&id))
    }

    /// A "Co-op: life: ..." line, at most 20 a minute.
    fn say_life(&mut self, now: Instant, msg: &str) {
        let (since, n) = &mut self.life_said;
        if since.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(60)) {
            *since = Some(now);
            *n = 0;
        }
        if *n < 20 {
            *n += 1;
            coop_log(msg);
        }
    }

    /// Kill / wreck events: what the player did to this game's own people and cars (read by
    /// `hook.rs`), told to the players near (each event twice, one id), when the server takes them.
    fn life_frame(&mut self, now: Instant, local: &LocalCoopFrame) {
        if !self.client.life_events_on() || !share_tuning().life_events {
            return;
        }
        if let Some((seen, me)) = &local.life_seen {
            let mine = |kind: u8, pos: [f32; 3]| {
                let what = match kind {
                    life::EXPLODED => police::CopyCrime::CarBlownUp,
                    _ => police::CopyCrime::Killed,
                };
                police::by_player(&police::CrimeSeen { what, law: false, id: 0, pos }, me)
            };
            for e in self.life.observe(seen, mine, now) {
                let what = match e.kind {
                    life::KILLED => "killed a person",
                    life::WRECKED => "wrecked a car",
                    _ => "blew up a car",
                };
                self.say_life(
                    now,
                    &format!(
                        "life: you {what} (model {:#x}) {:.0} m from you: told the players near (event {}), whose games do the same to their own nearest one",
                        e.model,
                        interp::dist(e.pos, me.pos),
                        e.id
                    ),
                );
            }
        }
        let out = self.life.take_out(now);
        if let Some(b) = self.client.life_events(&out) {
            self.send(&b);
        }
    }

    /// Traffic cars that became co-op cars (someone got in at the wheel): their copy here (or,
    /// for the owner, its own car) shows the co-op car, rather than a new copy.
    fn hand_traffic_to_cars(&mut self, now: Instant, out: &mut CoopTickActions) {
        let wanting: Vec<(u16, u64)> =
            self.book.cars.iter().filter(|c| c.entity == 0 && c.role == cars::Role::Draw).map(|c| (c.id, c.model)).collect();
        for (id, model) in wanting {
            if let Some((entity, driver)) = self.traffic.take_copy_for_car(id) {
                if self.book.bind_spawned(id, model, entity) {
                    traffic_destroy_later([driver]);
                } else {
                    traffic_destroy_later([driver, entity]);
                }
            }
        }
        let mut kept = Vec::new();
        for (entity, driver, vid, since) in std::mem::take(&mut self.traffic_taken) {
            let model = self.book.car(vid).filter(|c| c.entity == 0).map(|c| c.model);
            match model {
                Some(m) if self.book.bind_spawned(vid, m, entity) => {
                    coop_log(&format!("traffic: your traffic car is car #{vid} now (another player took it)"));
                    traffic_destroy_later([driver]);
                    out.traffic.eject.push(entity);
                }
                _ if now.duration_since(since) < Duration::from_secs(5) => kept.push((entity, driver, vid, since)),
                _ => {}
            }
        }
        self.traffic_taken = kept;
    }

    fn on_snapshot(&mut self, s: Snapshot, at: Instant, local: &LocalCoopFrame, sync_world: bool, out: &mut CoopTickActions, view: &mut (String, ServerInfo)) {
        let server_ms = self.client.clock.unwrap(s.server_time) as f64;
        let clock_now = self.client.clock.now(at).map(|v| v as f64);
        self.newest_ms = self.newest_ms.max(server_ms);
        view.1 = s.info;
        // Snapshots lost: ticks that never arrived, over the last few hundred.
        match self.last_tick {
            Some(last) if s.tick.wrapping_sub(last) as i32 > 0 => {
                self.ticks_expected += s.tick.wrapping_sub(last).min(100);
                self.ticks_seen += 1;
                self.last_tick = Some(s.tick);
            }
            None => self.last_tick = Some(s.tick),
            _ => {}
        }
        if self.ticks_expected >= 200 {
            self.loss_pct = (100 - (self.ticks_seen * 100 / self.ticks_expected).min(100)) as u8;
            self.ticks_seen = 0;
            self.ticks_expected = 0;
        }
        if sync_world && let Some(w) = s.world {
            let (clock, weather) = self.world.apply(w, (local.hour, local.minute), local.weather_id, at);
            out.sync_clock = out.sync_clock.or(clock);
            out.sync_weather = out.sync_weather.or(weather);
        }
        for e in &s.players {
            self.on_player(e, server_ms, clock_now);
        }
        out.despawn_entities.extend(self.book.on_snapshot(server_ms, clock_now, &s.vehicles));
        // Round trip: the snapshot echoes the seq of the last state of each car we report.
        let me = self.book.me();
        for v in s.vehicles.iter().filter(|v| me != 0 && v.controller == me) {
            if let Some(i) = self.sent_vehicle.iter().position(|&(id, seq, _)| id == v.id && seq == v.seq) {
                let rtt = at.saturating_duration_since(self.sent_vehicle[i].2).as_millis() as u32;
                self.sent_vehicle.drain(..=i);
                if self.rtt.len() == 20 {
                    self.rtt.pop_front();
                }
                self.rtt.push_back(rtt);
            }
        }
    }

    fn on_player(&mut self, e: &PlayerEntry, server_ms: f64, clock_now: Option<f64>) {
        let i = match self.players.iter().position(|p| p.id == e.id) {
            Some(i) => i,
            None => {
                if self.players.len() >= MAX_PLAYERS_SHOWN {
                    return;
                }
                coop_log(&format!("player '{}' (#{}) is near", e.name, e.id));
                self.players.push(RemotePlayer {
                    id: e.id,
                    name: e.name.clone(),
                    seq: None,
                    track: Track::default(),
                    latest: e.state,
                    drawn: e.state,
                    last_ms: server_ms,
                    ped_ptr: 0,
                    actions: None,
                    ped_status: None,
                    ped_looks: None,
                });
                self.players.len() - 1
            }
        };
        let p = &mut self.players[i];
        if server_ms < p.last_ms {
            // An older snapshot that arrived late.
            return;
        }
        p.last_ms = server_ms;
        p.name.clone_from(&e.name);
        p.take_state(e.seq, &e.state, &e.ext, server_ms, clock_now);
    }

    /// A player's state the server passed on the moment it arrived. Only players a snapshot
    /// already brought (it says who they are, and when they leave).
    fn on_player_update(&mut self, u: &PlayerUpdate, server_ms: f64, clock_now: Option<f64>) {
        if let Some(p) = self.players.iter_mut().find(|p| p.id == u.id) {
            self.updates_rx += 1;
            p.take_state(u.seq, &u.state, &u.ext, server_ms, clock_now);
        }
    }

    fn drop_missing_players(&mut self, out: &mut CoopTickActions) {
        let cutoff = self.newest_ms - PLAYER_TIMEOUT_MS;
        self.players.retain(|p| {
            if p.last_ms >= cutoff {
                return true;
            }
            coop_log(&format!("player '{}' (#{}) left or went out of range", p.name, p.id));
            if p.ped_ptr > 0x10000 {
                out.despawn_entities.push(p.ped_ptr);
            }
            false
        });
    }

    /// The lowest passenger seat of car `vehicle_id` no other player sits in.
    fn free_seat(&self, vehicle_id: u16) -> u8 {
        (1..=15u8)
            .find(|s| !self.players.iter().any(|p| p.latest.in_vehicle() && p.latest.vehicle_id == vehicle_id && p.latest.seat == *s))
            .unwrap_or(1)
    }

    fn driven_by_other(&self, vehicle_id: u16) -> bool {
        self.players.iter().any(|p| p.latest.is_driving() && p.latest.vehicle_id == vehicle_id)
    }

    /// Where the local player sits: the car and the seat number they claim. The game's word
    /// first, then the seat they were put in, then the sticky rules of [`tides_coop_proto::seat`]:
    /// never the driver's seat of a car another player drives unless the game says so. Each
    /// change is logged (at most [`SEAT_LOG_MAX`] lines per 10 s).
    fn local_seat(&mut self, now: Instant, local: &LocalCoopFrame) -> Option<(LocalSeat, u8)> {
        let car = self.book.car_by_entity(local.vehicle).map(|c| c.id);
        let input = SeatInput {
            car: local.vehicle,
            game_seat: local.game_seat,
            placed_seat: local.seat,
            other_driver: car.is_some_and(|id| self.driven_by_other(id)),
            free_seat: car.map_or(1, |id| self.free_seat(id)),
        };
        let t = now.duration_since(self.started).as_secs_f64() * 1000.0;
        let (choice, changed) = self.seat_keeper.decide(t, input);
        if changed {
            let line = match choice {
                None => "you are out of the car: on foot".to_owned(),
                Some(c) => {
                    let which = car.map_or_else(|| "a car the server does not know yet".to_owned(), |id| format!("car #{id}"));
                    if c.is_driver() {
                        format!("you drive {which} (seat 0: {})", c.why.describe())
                    } else {
                        format!("you ride in {which}, seat {} (a passenger: {})", c.seat, c.why.describe())
                    }
                }
            };
            self.log_seat(now, &line);
        }
        let c = choice?;
        Some((LocalSeat { entity: local.vehicle, model: local.vehicle_model, driver: c.is_driver() }, c.seat))
    }

    fn log_seat(&mut self, now: Instant, line: &str) {
        let (since, n, skipped) = &mut self.seat_log;
        if now.duration_since(*since) >= Duration::from_secs(10) {
            if *skipped > 0 {
                coop_log(&format!("({skipped} more seat changes in 10 s were not logged)"));
            }
            *since = now;
            *n = 0;
            *skipped = 0;
        }
        if *n < SEAT_LOG_MAX {
            *n += 1;
            coop_log(line);
        } else {
            *skipped += 1;
        }
    }

    /// Works out the seat, then sends the player's state (`state`: at [`Session::player_rate`])
    /// and the states of the cars this game simulates (`cars`: 20 times a second).
    fn send_states(&mut self, now: Instant, clock_now: Option<f64>, local: &LocalCoopFrame, state: bool, cars: bool) {
        let now_ms = clock_now.unwrap_or(self.newest_ms);
        let seat = self.local_seat(now, local);
        // At the wheel of a traffic copy: it is the player's car now (registered with a link).
        if let Some((s, _)) = seat
            && s.driver
            && let Some(driver) = self.traffic.release_seat(s.entity, now)
        {
            traffic_destroy_later([driver]);
        }
        let vehicle_id = self.book.local_tick(now_ms, seat.map(|s| s.0));
        for l in self.book.take_forget() {
            self.client.forget_vehicle(l);
        }
        if state {
            self.send_player_state(now, local, seat, vehicle_id);
        }
        if cars {
            self.send_car_states(now, now_ms, local, seat);
        }
    }

    fn send_player_state(&mut self, now: Instant, local: &LocalCoopFrame, seat: Option<(LocalSeat, u8)>, vehicle_id: u16) {
        let mut state = PlayerState {
            pos: local.pos,
            vel: local.vel,
            heading_deg: local.heading_deg,
            ped_model: local.ped_model,
            weapon_hash: local.weapon_hash,
            ..PlayerState::default()
        };
        if let Some((_, seat_no)) = seat {
            state.flags |= pflag::IN_VEHICLE;
            state.vehicle_id = vehicle_id;
            state.seat = seat_no;
        }
        let mut e = Vec::with_capacity(320);
        // States first, looks last: a state too big for MAX_EXT loses its looks, never these.
        ext::push(&mut e, ext::TAG_ACTIONS, &local.actions.to_bytes());
        if let Some(h) = &local.ped_status {
            ext::push(&mut e, ext::TAG_PED_STATUS, &h.to_bytes());
        }
        ext::push(&mut e, ext::TAG_TRAFFIC, &tides_coop_proto::traffic::capability(COOP_SHARE_TRAFFIC.load(Ordering::Relaxed)));
        if let Some(l) = &local.ped_looks
            && self.looks_sent.is_none_or(|(v, t)| v != l.version || now.duration_since(t) >= Duration::from_secs(1))
        {
            self.looks_sent = Some((l.version, now));
            ext::push(&mut e, ext::TAG_PED_LOOKS, &l.to_bytes());
        }
        let world = World { hour: local.hour, minute: local.minute, weather: local.weather_id };
        if let Some(b) = self.client.state(world, &state, &e) {
            self.states_tx += 1;
            self.send(&b);
        }
    }

    fn send_car_states(&mut self, now: Instant, now_ms: f64, local: &LocalCoopFrame, seat: Option<(LocalSeat, u8)>) {
        for r in self.book.reports() {
            let Some((st, status)) = local.car_states.iter().find(|(ent, _, _)| *ent == r.entity).map(|x| (x.1, x.2)) else {
                continue;
            };
            let mut ve = Vec::new();
            ext::push(&mut ve, ext::TAG_VEH_STATUS, &status.to_bytes());
            if r.vehicle_id == 0
                && let Some(link) = self.traffic.link_for(r.entity)
            {
                ext::push(&mut ve, ext::TAG_TRAFFIC_LINK, &link.to_bytes());
            }
            let driving_this = seat.is_some_and(|(s, n)| s.entity == r.entity && n == 0);
            if r.vehicle_id != 0
                && let Some(l) = self.book.looks_to_send(r.vehicle_id, if driving_this { local.veh_looks.as_ref() } else { None }, now_ms)
            {
                ext::push(&mut ve, ext::TAG_VEH_LOOKS, &l.to_bytes());
            }
            if let Some(b) = self.client.vehicle(r.vehicle_id, r.local_id, &st, &ve) {
                // Header (6), session (4), then the seq: matched against the snapshots' echo.
                if r.vehicle_id != 0 && b.len() >= 12 {
                    if self.sent_vehicle.len() >= 64 {
                        self.sent_vehicle.pop_front();
                    }
                    self.sent_vehicle.push_back((r.vehicle_id, u16::from_le_bytes([b[10], b[11]]), now));
                }
                self.send(&b);
            }
        }
    }

    fn render(&mut self, clock_now: f64, out: &mut CoopTickActions) {
        let mut delay = 0.0f64;
        let tuning = player_tuning();
        // Players where they are now (their newest state carried forward), a little ahead of the
        // estimated server clock to make up for the trip; or in the past, as cars.
        let (now_ms, prediction) = (clock_now + tuning.lead_ms(self.rtt.iter().min().copied()), tuning.prediction());
        for p in &mut self.players {
            let sampled = if tuning.dead_reckoning {
                p.track.dead_reckon_with(now_ms, &prediction)
            } else {
                delay = delay.max(p.track.delay_ms());
                p.track.sample(clock_now)
            };
            let Some(s) = sampled else { continue };
            p.drawn = s.state;
            let st = s.state;
            let seat_in = (st.in_vehicle() && st.vehicle_id != 0)
                .then(|| self.book.car(st.vehicle_id))
                .flatten()
                .filter(|c| c.entity != 0)
                .map(|c| (c.entity, st.seat));
            out.peers.push(RemotePeerRenderState {
                peer_id: u32::from(p.id),
                name: p.name.clone(),
                ped_model: st.ped_model,
                interp_pos: st.pos,
                interp_heading_deg: st.heading_deg,
                vel: st.vel,
                snapped: s.snapped,
                spawned_ped_ptr: p.ped_ptr,
                weapon_hash: st.weapon_hash,
                in_vehicle: st.in_vehicle(),
                seat_in,
                actions: p.actions,
                ped_status: p.ped_status,
                ped_looks: p.ped_looks.clone(),
            });
        }
        for d in self.book.draws(clock_now) {
            if d.entity == 0 {
                continue;
            }
            let st = d.sampled.state;
            out.cars.push(CoopCarRender {
                vehicle_id: d.id,
                model: d.model,
                entity: d.entity,
                pos: st.pos,
                rot: st.rot,
                vel: st.vel,
                snapped: d.sampled.snapped,
                looks: d.looks,
                flags: st.flags,
                health: st.health,
                steering: st.steering,
                status: d.status,
                inputs: d.inputs,
                now: d.now,
            });
        }
        for c in &self.book.cars {
            if c.role == cars::Role::Draw {
                delay = delay.max(c.track.delay_ms());
            }
        }
        self.render_delay_ms = delay.round() as u32;
        for (vehicle_id, model, st) in self.book.spawn_wants() {
            out.spawn_cars.push(CoopCarSpawn { vehicle_id, model, pos: st.pos, rot: st.rot });
        }
        (out.traffic.cars, out.traffic.peds) = self.traffic.draws(clock_now, Instant::now());
    }

    /// Shared traffic this frame: the role, the copies to spawn (nearest to the player first),
    /// what is not this game's own traffic, and whether to sweep.
    fn traffic_frame(&mut self, now: Instant, local: &LocalCoopFrame, out: &mut CoopTickActions) {
        let t = &mut out.traffic;
        t.follower = self.traffic.is_follower();
        t.sweep = self.traffic.sweep_due(now);
        let w = self.traffic.spawn_wants(local.pos);
        (t.spawn_cars, t.spawn_peds, t.spawn_drivers, t.preload) = (w.cars, w.peds, w.drivers, w.preload);
        traffic_destroy_later(self.traffic.expire_dispatch(now));
        t.copies = self.traffic.copy_entities();
        t.adopted = self.traffic.adopted.clone();
        // Other players' police units can be hurt whatever the role (hits go to their player).
        t.damageable = (t.follower || self.traffic.has_dispatch_copies()) && self.traffic.hits_on();
        t.police = self.traffic.role.police && share_traffic();
        if let Some(line) = self.traffic.stats_due(now) {
            coop_log(&line);
        }
    }

    /// Ends the session: says goodbye if joined and returns every entity it showed.
    fn finish(mut self) -> Vec<u64> {
        if let Some(b) = self.client.bye() {
            self.send(&b);
        }
        let mut out: Vec<u64> = self.players.iter().map(|p| p.ped_ptr).filter(|&p| p > 0x10000).collect();
        out.extend(self.book.clear());
        let (copies, kept) = self.traffic.clear();
        traffic_destroy_later(copies);
        if !kept.is_empty() {
            TRAFFIC_LEFT.lock().unwrap_or_else(|e| e.into_inner()).extend(kept);
            TRAFFIC_WORK.store(true, Ordering::Release);
        }
        for l in self.book.take_log() {
            coop_log(&l);
        }
        out
    }
}

fn end_message(end: &End) -> String {
    match end {
        End::Closed(Closed::Server(DisconnectReason::VersionMismatch)) | End::Closed(Closed::Version { .. }) | End::Undecodable => {
            VERSION_MISMATCH_TEXT.to_owned()
        }
        End::Closed(c) => c.message(),
    }
}

fn end_log(end: &End) -> String {
    match end {
        End::Closed(Closed::Server(DisconnectReason::VersionMismatch)) => format!(
            "version mismatch: the server turned this trainer away (it speaks another co-op version; this trainer speaks v{COOP_PROTO_VER}). {VERSION_MISMATCH_TEXT}"
        ),
        End::Closed(Closed::Version { server }) => format!(
            "version mismatch: the server speaks co-op v{server}, this trainer v{COOP_PROTO_VER} ({}). {VERSION_MISMATCH_TEXT}",
            version_mismatch_message(COOP_PROTO_VER, *server)
        ),
        End::Undecodable => format!(
            "version mismatch: the server's packets say co-op v{COOP_PROTO_VER} but cannot be read by this build. {VERSION_MISMATCH_TEXT}"
        ),
        End::Closed(c) => format!("disconnected: {}", c.message()),
    }
}

impl CoopRuntime {
    /// Removes the session and the server this game hosts; returns the entities to remove.
    /// `unloading`: the trainer is being unloaded (inside the loader lock), so no thread is waited
    /// for or started: they are told to stop and end by themselves.
    fn teardown(&mut self, unloading: bool) -> Vec<u64> {
        let mut out = std::mem::take(&mut self.deferred_despawn);
        if let Some(s) = self.session.take() {
            out.extend(s.finish());
        }
        if let Some(h) = self.host.take() {
            if unloading {
                h.command("stop");
                std::mem::forget(h);
            } else {
                // Stopping waits for its threads: not on the game's thread.
                let _ = std::thread::Builder::new().name("tides-server-stop".into()).spawn(move || {
                    let _ = h.stop();
                });
            }
            coop_log("stopped the server this game hosted");
        }
        self.mode = COOP_MODE_OFF;
        self.bind_display.clear();
        self.remote_display.clear();
        self.server_name.clear();
        self.server_info = ServerInfo::default();
        COOP_ACTIVE.store(false, Ordering::Release);
        COOP_MODE.store(COOP_MODE_OFF, Ordering::Release);
        out
    }

    /// Lines from the server this game hosts: to the log, joins and leaves as toasts.
    fn poll_host(&mut self) {
        let Some(h) = &self.host else { return };
        for ev in h.poll_events() {
            match ev {
                tides_server::Event::Line(l) => {
                    coop_log(&format!("your server: {l}"));
                    if let Some((who, _)) = l.split_once(" joined from ") {
                        push_notice(&format!("{who} joined your game"));
                    } else if l.contains(" left (") {
                        push_notice(l.split(". ").next().unwrap_or(&l));
                    }
                }
                tides_server::Event::Ready { port, v4, v6 } => {
                    coop_log(&format!("your server is listening on port {port} (IPv4 {v4}, IPv6 {v6})"));
                }
                tides_server::Event::Stopped => coop_log("your server stopped"),
            }
        }
    }
}

/// Our own player id on the server (0 when not joined).
pub fn local_peer_id() -> u32 {
    runtime().session.as_ref().and_then(|s| s.client.player_id()).map_or(0, u32::from)
}

fn parse_address(peer_addr: &str) -> Result<SocketAddr, String> {
    let trimmed = peer_addr.trim();
    if trimmed.is_empty() {
        return Err("Empty server address".to_owned());
    }
    let normalized = if trimmed.starts_with('[') || trimmed.contains(':') && trimmed.matches(':').count() == 1 {
        trimmed.to_owned()
    } else if trimmed.contains(':') {
        // A bare IPv6 address: add the default port.
        format!("[{trimmed}]:{DEFAULT_COOP_PORT}")
    } else {
        format!("{trimmed}:{DEFAULT_COOP_PORT}")
    };
    normalized
        .to_socket_addrs()
        .map_err(|e| format!("Invalid address '{normalized}': {e}"))?
        .next()
        .ok_or_else(|| format!("Could not resolve '{normalized}'"))
}

/// Ends any session from a thread other than the game's: its entities are removed by the next
/// main tick of the session that follows.
fn leave_for_new_session() {
    let leftovers = leave_lobby();
    runtime().deferred_despawn.extend(leftovers);
}

fn join_inner(addr: SocketAddr, name: &str, local_port: u16, host: Option<tides_server::ServerHandle>, bind_display: String) -> Result<String, String> {
    let bind = match addr.ip() {
        IpAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, local_port)),
        IpAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, local_port)),
    };
    let sock = UdpSocket::bind(bind).map_err(|e| format!("UDP bind failed: {e}"))?;
    let name = clean_name(name, "Player");
    let session = Session::new(sock, addr, &name)?;
    let display = addr.to_string();
    {
        let mut rt = runtime();
        rt.mode = if host.is_some() { COOP_MODE_HOST } else { COOP_MODE_CLIENT };
        rt.player_name = name.clone();
        rt.bind_display = bind_display;
        rt.remote_display = display.clone();
        rt.session = Some(session);
        rt.host = host;
        rt.server_name.clear();
        rt.server_info = ServerInfo::default();
        COOP_MODE.store(rt.mode, Ordering::Release);
    }
    COOP_TX_PACKETS.store(0, Ordering::Relaxed);
    COOP_RX_PACKETS.store(0, Ordering::Relaxed);
    COOP_ACTIVE.store(true, Ordering::Release);
    coop_log(&format!("joining {display} as '{name}' (co-op v{COOP_PROTO_VER})"));
    Ok(display)
}

/// "Host in Your Game": runs a `tides-server` inside this game on `port` and joins it, exactly as
/// friends join it. Returns the addresses friends can use.
pub fn host_lobby(port: u16, player_name: &str) -> Result<String, String> {
    host_lobby_from(port, player_name, 0, true)
}

/// `upnp`: ask the router to open the port (off in tests: they never touch the network).
fn host_lobby_from(port: u16, player_name: &str, local_port: u16, upnp: bool) -> Result<String, String> {
    leave_for_new_session();
    let name = clean_name(player_name, "Host");
    let cfg = tides_server::Config { name: format!("{name}'s game"), port, upnp, ..tides_server::Config::default() };
    let handle = tides_server::start(cfg).map_err(|e| {
        coop_log(&format!("could not host on port {port}: {e}"));
        format!("Port {port} is busy ({e}). If a server already runs on this PC, use Join Server with 127.0.0.1:{port}")
    })?;
    let port = handle.port();
    let (v4, v6) = tides_server::local_addresses();
    let mut shown: Vec<String> = Vec::new();
    if let Some(a) = v4 {
        shown.push(format!("{a}:{port}"));
    }
    if let Some(a) = v6 {
        shown.push(format!("[{a}]:{port}"));
    }
    if shown.is_empty() {
        shown.push(format!("127.0.0.1:{port} (this PC only)"));
    }
    let bind_display = shown.join("  or  ");
    coop_log(&format!("hosting in your game on port {port}: friends join {bind_display}"));
    join_inner(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), &name, local_port, Some(handle), bind_display.clone())?;
    Ok(bind_display)
}

/// Joins a server (`address:port`, `[IPv6]:port`, or a name; the default port when left out).
pub fn join_lobby(peer_addr: &str, player_name: &str) -> Result<String, String> {
    join_lobby_from(peer_addr, player_name, 0)
}

fn join_lobby_from(peer_addr: &str, player_name: &str, local_port: u16) -> Result<String, String> {
    let addr = parse_address(peer_addr)?;
    leave_for_new_session();
    join_inner(addr, player_name, local_port, None, String::new())
}

/// Leaves (saying goodbye), stops the server this game hosts and the loopback test player, and
/// returns every entity shown for the session for `hook.rs` to remove.
pub fn leave_lobby() -> Vec<u64> {
    stop_loopback_test_peer();
    let out = runtime().teardown(false);
    out
}

/// Called when the trainer unloads (from `DllMain`, inside the loader lock): says goodbye and
/// tells every co-op thread to stop, without waiting for any.
pub fn shutdown() {
    COOP_LOOPBACK_ON.store(false, Ordering::Release);
    let mut rt = runtime();
    if let Some(lb) = rt.loopback.take() {
        lb.stop.store(true, Ordering::Release);
    }
    let _ = rt.teardown(true);
}

/// The server address to send a test player to (the one we are on).
fn current_server() -> Option<SocketAddr> {
    runtime().session.as_ref().map(|s| s.server)
}

/// A test player (protocol v2, its own connection) that joins the server you are on and goes round
/// in circles near `anchor`: on foot, or driving a car of `car_model` when it is not 0. Hosts in
/// your game first if you are not on a server.
pub fn start_loopback_test_peer(anchor: [f32; 3], ped_model: u64, car_model: u64) -> Result<String, String> {
    start_loopback_from(anchor, ped_model, car_model, 0, DEFAULT_COOP_PORT)
}

fn start_loopback_from(anchor: [f32; 3], ped_model: u64, car_model: u64, local_port: u16, host_port: u16) -> Result<String, String> {
    if !is_active() {
        let upnp = !cfg!(test);
        host_lobby_from(host_port, "Host", 0, upnp).or_else(|_| host_lobby_from(0, "Host", 0, upnp))?;
    }
    stop_loopback_test_peer();
    let server = current_server().ok_or("Not on a server")?;
    let bind = match server.ip() {
        IpAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, local_port)),
        IpAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, local_port)),
    };
    let sock = UdpSocket::bind(bind).map_err(|e| format!("Test player socket: {e}"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::Builder::new()
        .name("tides-coop-test-player".into())
        .spawn(move || run_loopback_player(sock, server, flag, anchor, ped_model, car_model))
        .map_err(|e| format!("Test player thread: {e}"))?;
    runtime().loopback = Some(LoopbackHandle { stop, thread: Some(thread) });
    COOP_LOOPBACK_ON.store(true, Ordering::Release);
    coop_log(&format!(
        "test player joining {server} ({}) near {:.0}, {:.0}, {:.0}",
        if car_model != 0 { format!("driving model {car_model:#x}") } else { "on foot".to_owned() },
        anchor[0],
        anchor[1],
        anchor[2]
    ));
    Ok(server.to_string())
}

fn run_loopback_player(sock: UdpSocket, server: SocketAddr, stop: Arc<AtomicBool>, anchor: [f32; 3], ped_model: u64, car_model: u64) {
    let _ = sock.set_nonblocking(true);
    let send = |b: &[u8]| {
        let _ = sock.send_to(b, server);
    };
    let mut client = Client::new("LoopbackP2", Instant::now());
    let start = Instant::now();
    let mut buf = [0u8; COOP_MAX_PACKET + 1];
    // Its state at the rate the server asks for, its car's 20 times a second.
    let mut next = Instant::now();
    let mut next_car = next;
    while !stop.load(Ordering::Relaxed) {
        for _ in 0..64 {
            match sock.recv_from(&mut buf) {
                Ok((n, _)) => {
                    let _ = client.receive(&buf[..n], Instant::now());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => {}
            }
        }
        if let Some(ClientEvent::Closed(c)) = client.poll(Instant::now()) {
            coop_log(&format!("test player: {}", c.message()));
            break;
        }
        for b in client.take_outgoing() {
            send(&b);
        }
        if client.closed().is_some() {
            break;
        }
        if client.is_joined() {
            let t = start.elapsed().as_secs_f32();
            let (r, w) = if car_model != 0 { (18.0f32, 0.45f32) } else { (6.5, 0.55) };
            let a = t * w;
            let pos = [anchor[0] + a.cos() * r, anchor[1] + a.sin() * r, anchor[2]];
            let vel = [-a.sin() * r * w, a.cos() * r * w, 0.0];
            let heading = interp::heading_of(vel);
            let mut ps = PlayerState { pos, vel, heading_deg: heading, ped_model, ..PlayerState::default() };
            // It acts out a round of states (sync::test_player_ped / test_player_car) so the
            // receiving side can be checked in game; driving, it only drives.
            let (actions, health) = if car_model != 0 { (ActionState::default(), PedStatus { health: 200.0, max_health: 200.0 }) } else { sync::test_player_ped(t) };
            if car_model != 0 {
                ps.flags = pflag::IN_VEHICLE;
                ps.vehicle_id = client.vehicle_id_for(1).unwrap_or(0);
            }
            if car_model != 0 && Instant::now() >= next_car {
                next_car += SEND_EVERY;
                if next_car <= Instant::now() {
                    next_car = Instant::now() + SEND_EVERY;
                }
                // Going round counter-clockwise: the wheel turned a little to the left.
                let (flags, health, steering, status) = sync::test_player_car(t, 0.3).encode();
                let vs = VehicleState { model: car_model, pos, rot: quat_from_heading(heading), vel, health, steering, flags };
                let mut ve = Vec::new();
                ext::push(&mut ve, ext::TAG_VEH_STATUS, &status.to_bytes());
                if let Some(b) = client.vehicle(0, 1, &vs, &ve) {
                    send(&b);
                }
            }
            let mut e = Vec::new();
            ext::push(&mut e, ext::TAG_ACTIONS, &actions.to_bytes());
            ext::push(&mut e, ext::TAG_PED_STATUS, &health.to_bytes());
            if let Some(b) = client.state(World { hour: 12, minute: 0, weather: -1 }, &ps, &e) {
                send(&b);
            }
        }
        next += Duration::from_secs_f64(1.0 / f64::from(client.player_rate().max(1)));
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
    if let Some(b) = client.bye() {
        send(&b);
    }
}

/// Stops the test player (it says goodbye to the server).
pub fn stop_loopback_test_peer() {
    COOP_LOOPBACK_ON.store(false, Ordering::Release);
    let handle = runtime().loopback.take();
    if let Some(mut lb) = handle {
        lb.stop.store(true, Ordering::Release);
        if let Some(jh) = lb.thread.take() {
            let _ = jh.join();
        }
    }
}

/// The first other player's name and where they are drawn (for "Teleport to Peer").
pub fn first_peer_pos() -> Option<(String, [f32; 3])> {
    let rt = runtime();
    let p = rt.session.as_ref()?.players.first()?;
    Some((p.name.clone(), p.drawn.pos))
}

/// Records the person spawned to show a player.
pub fn set_peer_ped_ptr(peer_id: u32, ped_ptr: u64) {
    let mut rt = runtime();
    if let Some(s) = rt.session.as_mut()
        && let Some(p) = s.players.iter_mut().find(|p| u32::from(p.id) == peer_id)
    {
        p.ped_ptr = ped_ptr;
    }
}

/// The entities of the cars to report this tick (yours and the ones handed to you), when a send
/// is due; None otherwise. `hook.rs` reads their states into [`LocalCoopFrame::car_states`].
pub fn cars_to_report() -> Option<Vec<u64>> {
    if !is_active() {
        return None;
    }
    let rt = COOP_RUNTIME.try_lock().ok()?;
    let s = rt.session.as_ref()?;
    s.send_due(Instant::now()).then(|| s.book.report_entities())
}

/// A copy of car `vehicle_id` spawned: where to put it (position, rotation) if it is still
/// wanted; None means remove it (not wanted any more, or a copy is already there).
pub fn car_spawned(vehicle_id: u16, model: u64, entity: u64) -> Option<([f32; 3], [f32; 4])> {
    let mut rt = runtime();
    let s = rt.session.as_mut()?;
    if !s.book.bind_spawned(vehicle_id, model, entity) {
        return None;
    }
    let st = s.book.car(vehicle_id)?.track.latest().copied()?;
    coop_log(&format!("car #{vehicle_id} (model {model:#x}) is shown at {:.0}, {:.0}, {:.0}", st.pos[0], st.pos[1], st.pos[2]));
    Some((st.pos, st.rot))
}

/// The car the player sits in is car `vehicle_id` (same model, same place): use it rather than
/// spawning a copy.
pub fn car_adopt(vehicle_id: u16, entity: u64) -> bool {
    let mut rt = runtime();
    rt.session.as_mut().is_some_and(|s| s.book.adopt(vehicle_id, entity))
}

/// Whether `entity` is a car of the session (shown, or reported).
pub fn is_session_car(entity: u64) -> bool {
    let rt = runtime();
    rt.session.as_ref().is_some_and(|s| s.book.car_by_entity(entity).is_some() || s.book.pending.iter().any(|p| p.entity == entity))
}

/// Every entity co-op shows or keeps in this game: other players' people, the session's cars and
/// the traffic copies. Clearing the area and the follower's sweep leave them alone.
pub fn session_entities() -> Vec<u64> {
    let mut v = traffic_entities();
    if let Ok(rt) = COOP_RUNTIME.try_lock()
        && let Some(s) = rt.session.as_ref()
    {
        v.extend(s.players.iter().map(|p| p.ped_ptr).filter(|&p| p > 0x10000));
        v.extend(s.book.cars.iter().map(|c| c.entity).filter(|&e| e != 0));
        v.extend(s.book.pending.iter().map(|p| p.entity).filter(|&e| e != 0));
    }
    v
}

/// A car of the session looked gone from this game (its pool check failed). `seated`: the game
/// says the player sits in it right now, so it is not gone (logged, at most every 10 s).
pub fn car_entity_gone(entity: u64, seated: bool) {
    let mut rt = runtime();
    if let Some(s) = rt.session.as_mut() {
        s.book.entity_gone_while(entity, seated);
        for l in s.book.take_log() {
            coop_log(&l);
        }
    }
}

/// For an owner, when its traffic is to be read now: Some(a whole set, with the pedestrians) or
/// Some(false): only the cars, for an update (round 2) or a cars-only list (older servers).
/// `hook.rs` reads it into [`LocalCoopFrame::traffic_seen`].
/// With it, where the other players of the group are: the scan covers them too, and keeps what
/// is nearest to the nearest of them ([`traffic::rank_for_group`]).
pub fn traffic_scan_request() -> Option<(bool, Vec<[f32; 3]>)> {
    if !is_active() {
        return None;
    }
    let mut rt = COOP_RUNTIME.try_lock().ok()?;
    let s = rt.session.as_mut().filter(|s| s.client.is_joined())?;
    let with_peds = s.traffic.scan_due(Instant::now())?;
    Some((with_peds, s.group_points()))
}

/// Another player's kill / wreck event was applied to `entity` (one of this game's own): what
/// happens to it is not told back as ours.
pub fn life_applied(entity: u64) {
    if let Some(s) = runtime().session.as_mut() {
        s.life.applied_to(entity, Instant::now());
    }
}

/// Kill / wreck events: whether to read this game's own people and cars near the player now
/// ([`LocalCoopFrame::life_seen`]): joined to a server that passes them on, `[coop] life_events`
/// on, four times a second.
pub fn life_scan_request() -> bool {
    if !is_active() || !share_tuning().life_events {
        return false;
    }
    let Ok(mut rt) = COOP_RUNTIME.try_lock() else { return false };
    let Some(s) = rt.session.as_mut().filter(|s| s.client.is_joined() && s.client.life_events_on()) else { return false };
    s.life.scan_due(Instant::now())
}

/// Police: whether to read this game's dispatched units now ([`LocalCoopFrame::dispatch_seen`]):
/// a sharing player with a server that takes police sets, ten times a second.
pub fn dispatch_scan_request() -> bool {
    if !is_active() {
        return false;
    }
    let Ok(mut rt) = COOP_RUNTIME.try_lock() else { return false };
    let Some(s) = rt.session.as_mut().filter(|s| s.client.is_joined()) else { return false };
    s.traffic.dispatch_scan_due(share_traffic(), Instant::now())
}

/// Police: what fitting a look on traffic copy `entity` did (`done`: it has the look).
pub fn traffic_look_result(entity: u64, done: bool) {
    if let Some(s) = runtime().session.as_mut() {
        s.traffic.look_result(entity, done);
    }
}

/// Police: whether the game took the siren state set on traffic copy `entity`.
pub fn traffic_siren_result(entity: u64, took: bool) {
    if let Some(s) = runtime().session.as_mut() {
        s.traffic.siren_result(entity, took);
    }
}

/// A traffic car copy spawned: where to put it, or None to remove it (no longer wanted).
pub fn traffic_car_spawned(id: u16, model: u64, entity: u64) -> Option<([f32; 3], [f32; 4])> {
    let mut rt = runtime();
    rt.session.as_mut()?.traffic.bind_car(id, model, entity)
}

/// A traffic pedestrian copy spawned: false to remove it.
pub fn traffic_ped_spawned(id: u16, entity: u64) -> bool {
    let mut rt = runtime();
    rt.session.as_mut().is_some_and(|s| s.traffic.bind_ped(id, entity))
}

/// A cosmetic driver for traffic car copy `id` spawned: false to remove it.
pub fn traffic_driver_spawned(id: u16, ped: u64) -> bool {
    let mut rt = runtime();
    rt.session.as_mut().is_some_and(|s| s.traffic.bind_driver(id, ped))
}

/// An entity of shared traffic (a copy, a driver, a taken-over car or person) is gone from the
/// game, or was removed by `hook.rs`.
pub fn traffic_entity_gone(entity: u64) {
    if let Some(s) = runtime().session.as_mut() {
        s.traffic.entity_gone(entity);
    }
    let mut left = TRAFFIC_LEFT.lock().unwrap_or_else(|e| e.into_inner());
    left.retain(|a| a.entity != entity);
    for a in left.iter_mut().filter(|a| a.driver == entity) {
        a.driver = 0;
    }
}

/// Every traffic copy and cosmetic driver: never this game's own traffic (taken-over cars and
/// people are: they are reported, and clearing the area may remove them).
pub fn traffic_entities() -> Vec<u64> {
    match COOP_RUNTIME.try_lock() {
        Ok(rt) => rt.session.as_ref().map_or_else(Vec::new, |s| s.traffic.copy_entities()),
        Err(_) => Vec::new(),
    }
}

/// A follower: what `hook.rs` read from the copies near the player (hits for the owner; copies a
/// kill or wreck here was never confirmed for are removed, to come back as the owner has them).
/// Returns the crimes done to copies, which no one in this game reports (`police::StandIn`).
pub fn traffic_observe(readings: &[traffic::CopyReading]) -> Vec<police::CrimeSeen> {
    let (destroy, crimes) = match runtime().session.as_mut() {
        Some(s) => (s.traffic.observe(readings, Instant::now()), s.traffic.take_crimes()),
        None => return Vec::new(),
    };
    traffic_destroy_later(destroy);
    crimes
}

/// Taken-over entities an ended session left behind (removed by `hook.rs` once far).
pub fn traffic_left() -> Vec<traffic::Adopted> {
    TRAFFIC_LEFT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Cars another player drives that you can ride in: (entity, free passenger seat).
pub fn enterable_cars() -> Vec<(u64, u8)> {
    let rt = runtime();
    let Some(s) = rt.session.as_ref() else { return Vec::new() };
    s.book
        .cars
        .iter()
        .filter(|c| c.entity != 0 && c.role == cars::Role::Draw && s.driven_by_other(c.id))
        .map(|c| (c.entity, s.free_seat(c.id)))
        .collect()
}

/// Updates the camera used to project name tags (only while co-op is on).
pub fn update_camera_cache(pos: [f32; 3], right: [f32; 3], fwd: [f32; 3], up: [f32; 3], vfov_deg: f32) {
    if let Ok(mut c) = COOP_CAM_CACHE.try_lock() {
        c.valid = true;
        c.pos = pos;
        c.right = right;
        c.fwd = fwd;
        c.up = up;
        c.vfov_deg = vfov_deg.clamp(20.0, 120.0);
    }
}

/// 3D -> 2D perspective projection with the engine's right-handed `[right, forward, up]` camera
/// basis. `Some([x, y])` if the point is in front of the camera (more than 0.25 m).
#[allow(clippy::too_many_arguments)]
pub fn world_to_screen(
    world_pos: [f32; 3],
    cam_pos: [f32; 3],
    cam_right: [f32; 3],
    cam_fwd: [f32; 3],
    cam_up: [f32; 3],
    vfov_deg: f32,
    screen_w: f32,
    screen_h: f32,
) -> Option<[f32; 2]> {
    if screen_w <= 1.0 || screen_h <= 1.0 {
        return None;
    }
    let d = [world_pos[0] - cam_pos[0], world_pos[1] - cam_pos[1], world_pos[2] - cam_pos[2]];
    let z = d[0] * cam_fwd[0] + d[1] * cam_fwd[1] + d[2] * cam_fwd[2];
    if z <= 0.25 {
        return None;
    }
    let x = d[0] * cam_right[0] + d[1] * cam_right[1] + d[2] * cam_right[2];
    let y = d[0] * cam_up[0] + d[1] * cam_up[1] + d[2] * cam_up[2];
    let tan_half_v = (vfov_deg.clamp(20.0, 120.0).to_radians() * 0.5).tan().max(0.05);
    let aspect = screen_w / screen_h;
    let ndc_x = x / (z * tan_half_v * aspect);
    let ndc_y = y / (z * tan_half_v);
    if !ndc_x.is_finite() || !ndc_y.is_finite() || ndc_x.abs() > 1.2 || ndc_y.abs() > 1.2 {
        return None;
    }
    Some([(ndc_x * 0.5 + 0.5) * screen_w, (0.5 - ndc_y * 0.5) * screen_h])
}

/// Name tags of the other players (1.15 m above where they are drawn) on a `screen_w` x
/// `screen_h` canvas, for `render.rs`.
pub fn project_peer_nametags(screen_w: f32, screen_h: f32) -> Vec<CoopNametag> {
    if !should_draw_nametags() {
        return Vec::new();
    }
    let cam = match COOP_CAM_CACHE.try_lock() {
        Ok(c) if c.valid => *c,
        _ => return Vec::new(),
    };
    let Ok(rt) = COOP_RUNTIME.try_lock() else {
        return Vec::new();
    };
    let Some(s) = rt.session.as_ref() else { return Vec::new() };
    let mut tags = Vec::with_capacity(s.players.len());
    for p in &s.players {
        let base = p.drawn.pos;
        let head = [base[0], base[1], base[2] + 1.15];
        if let Some([sx, sy]) = world_to_screen(head, cam.pos, cam.right, cam.fwd, cam.up, cam.vfov_deg, screen_w, screen_h) {
            let dist = interp::dist(base, cam.pos);
            if dist <= 500.0 {
                tags.push(CoopNametag { label: p.name.clone(), screen_x: sx, screen_y: sy, distance_m: dist, in_vehicle: p.drawn.in_vehicle() });
            }
        }
    }
    tags
}

/// The main-thread pump: receives, sends at 20 Hz, and says what to show. Costs nothing (returns
/// at once) while co-op is off.
pub fn tick_network_and_peers(local: &LocalCoopFrame) -> CoopTickActions {
    let mut out = CoopTickActions::default();
    if !is_active() {
        return out;
    }
    let now = Instant::now();
    let Ok(mut rt) = COOP_RUNTIME.try_lock() else {
        return out;
    };
    out.despawn_entities.append(&mut rt.deferred_despawn);
    rt.poll_host();
    let sync_world = COOP_SYNC_WORLD.load(Ordering::Relaxed);
    let mut view = (rt.server_name.clone(), rt.server_info);
    let end = match rt.session.as_mut() {
        Some(s) => s.pump(now, local, sync_world, &mut out, &mut view),
        None => None,
    };
    (rt.server_name, rt.server_info) = view;
    if let Some(end) = end {
        coop_log(&end_log(&end));
        push_notice(&end_message(&end));
        out.despawn_entities.extend(rt.teardown(false));
        out.peers.clear();
        out.cars.clear();
        out.spawn_cars.clear();
    }
    out
}

// ---- Clothes on a player's copy -------------------------------------------------------------
//
// The copy first gets the player's outfit, then each item on top of it through the trainer's
// MetaPed item queue (`apply_metaped_item_direct`, which has no player check:
// docs/research/looks/NOTES.md, Q1). What to put on and take off is worked out here; hook.rs
// reads what the copy wears and calls the game.

/// What to change on a player's copy so it wears what they wear.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DressPlan {
    /// Items to put on, as (item, variation).
    pub put_on: Vec<(u32, u32)>,
    /// Categories to empty: the copy wears something there that the player does not wear.
    pub take_off: Vec<u32>,
    /// How many of the player's items the copy wears (whatever the colour).
    pub worn: usize,
    /// How many items the copy wears that the player does not.
    pub extra: usize,
}

/// What to do to a copy that wears `worn` (category, item, variation; base body parts left out,
/// as the sender leaves them out) so it wears `want`.
///
/// Items are put on unless the copy wears the same item in the same variation (an unknown
/// variation, 0, matches any). Categories are emptied only when `want` lists every item the
/// player wears: it has some, and was not cut at [`PedLooks::MAX_ITEMS`] (an empty list may be a
/// failed read on their side, and must never undress the copy).
pub fn plan_dress(want: &PedLooks, worn: &[(u32, u32, u32)]) -> DressPlan {
    let want_items: Vec<(u32, u32)> = want.items.iter().map(|&it| ((it >> 32) as u32, it as u32)).filter(|&(i, _)| i != 0).collect();
    let mut plan = DressPlan::default();
    for &(item, var) in &want_items {
        let mut same_item = worn.iter().filter(|&&(_, i, _)| i == item).peekable();
        if same_item.peek().is_some() {
            plan.worn += 1;
        }
        let on = same_item.any(|&(_, _, v)| v == var || v == 0 || var == 0);
        if !on && !plan.put_on.contains(&(item, var)) {
            plan.put_on.push((item, var));
        }
    }
    let complete = !want_items.is_empty() && want.items.len() < PedLooks::MAX_ITEMS;
    for &(cat, item, _) in worn {
        if item == 0 || want_items.iter().any(|&(i, _)| i == item) {
            continue;
        }
        plan.extra += 1;
        if complete && cat != 0 && !plan.take_off.contains(&cat) {
            plan.take_off.push(cat);
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_is_dressed_with_what_it_lacks_and_never_undressed_by_a_partial_list() {
        let item = |i: u32, v: u32| (u64::from(i) << 32) | u64::from(v);
        let want = PedLooks { version: 1, outfit: 0x0F, items: vec![item(0xA1, 0x11), item(0xB2, 0x22), item(0xC3, 0)] };
        // The copy wears the outfit's hat (category 7) and the jacket in another colour.
        let worn = [(5, 0xA1, 0x99), (7, 0x7A7, 0x1), (8, 0xC3, 0x5)];
        let p = plan_dress(&want, &worn);
        assert_eq!(p.put_on, [(0xA1, 0x11), (0xB2, 0x22)], "the jacket's colour, and the item it lacks");
        assert_eq!((p.worn, p.extra), (2, 1));
        assert_eq!(p.take_off, [7], "the hat they do not wear");
        // Dressed: nothing left to do.
        let dressed = [(5, 0xA1, 0x11), (6, 0xB2, 0x22), (8, 0xC3, 0x5)];
        assert_eq!(plan_dress(&want, &dressed), DressPlan { put_on: vec![], take_off: vec![], worn: 3, extra: 0 });
        // An unknown colour on either side counts as the same.
        assert!(plan_dress(&want, &[(5, 0xA1, 0), (6, 0xB2, 0x22), (8, 0xC3, 0x5)]).put_on.is_empty());
        // No items from them (maybe a failed read): put nothing on, take nothing off.
        let none = PedLooks { version: 2, outfit: 0x0F, items: vec![] };
        let p = plan_dress(&none, &worn);
        assert_eq!((p.put_on.len(), p.take_off.len(), p.extra), (0, 0, 3));
        // A list cut at MAX_ITEMS: put on, but take nothing off.
        let cut = PedLooks { version: 3, outfit: 0, items: (1..=PedLooks::MAX_ITEMS as u32).map(|i| item(0x100 + i, 1)).collect() };
        let p = plan_dress(&cut, &worn);
        assert_eq!((p.put_on.len(), p.take_off.len()), (PedLooks::MAX_ITEMS, 0));
    }

    /// A port from the range set aside for this machine's tests (`HANGAR_PORT_BASE`), else 0 (any).
    fn test_port(offset: u16) -> u16 {
        std::env::var("HANGAR_PORT_BASE").ok().and_then(|b| b.parse::<u16>().ok()).map_or(0, |b| b + offset)
    }

    /// Diagnosis 1 of the first two-player test: riding in a car someone else drives, with the
    /// car handed to you by the server (you simulate it) and the seat you were put in forgotten,
    /// the old rule claimed the driver's seat. Now you stay a passenger until the game says you
    /// moved to the wheel or you leave the car.
    #[test]
    fn a_passenger_in_a_car_handed_to_them_never_claims_the_wheel() {
        let sock = UdpSocket::bind(("127.0.0.1", test_port(9))).expect("test socket");
        let server = SocketAddr::from(([127, 0, 0, 1], test_port(10).max(1)));
        let mut s = Session::new(sock, server, "Tester").expect("session");
        const ME: u16 = 1;
        const ANN: u16 = 2;
        const CAR: u16 = 5;
        const COPY: u64 = 0xC0C0_0000;
        let model = 0xFA57;
        s.book = CarBook::new(ME);
        // The server says you simulate car 5 (the hand-over the old server made every second),
        // and its copy is the car you sit in.
        let entry = VehicleEntry { id: CAR, controller: ME, seq: 1, state: VehicleState { model, ..VehicleState::default() }, ext: Vec::new() };
        s.book.on_snapshot(0.0, None, &[entry]);
        assert!(s.book.bind_spawned(CAR, model, COPY));
        let ann_state = |driving: bool| PlayerState {
            flags: if driving { pflag::IN_VEHICLE } else { 0 },
            vehicle_id: if driving { CAR } else { 0 },
            ..PlayerState::default()
        };
        s.players.push(RemotePlayer {
            id: ANN,
            name: "Ann".into(),
            seq: Some(1),
            track: Track::default(),
            latest: ann_state(true),
            drawn: PlayerState::default(),
            last_ms: 0.0,
            ped_ptr: 0,
            actions: None,
            ped_status: None,
            ped_looks: None,
        });
        let frame = |seat: Option<u8>, game_seat: Option<u8>| LocalCoopFrame { vehicle: COPY, vehicle_model: model, seat, game_seat, ..LocalCoopFrame::default() };
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // Ann drives, the game cannot say: a passenger (seat 1), although you simulate the car.
        let (seat, n) = s.local_seat(at(0), &frame(None, None)).unwrap();
        assert_eq!((seat.driver, n), (false, 1));
        // Ann's state flickers (not driving in the newest snapshot): still a passenger.
        s.players[0].latest = ann_state(false);
        for i in 1..100 {
            let (seat, n) = s.local_seat(at(i * 50), &frame(None, None)).unwrap();
            assert_eq!((seat.driver, n), (false, 1), "tick {i}");
        }
        // The game says you moved to the wheel: the driver.
        let (seat, n) = s.local_seat(at(6000), &frame(None, Some(0))).unwrap();
        assert_eq!((seat.driver, n), (true, 0));
        // Out of the car for good, then into a car nobody drives: the driver (as before).
        assert!(s.local_seat(at(6050), &LocalCoopFrame::default()).is_none());
        assert!(s.local_seat(at(9000), &LocalCoopFrame::default()).is_none());
        let other = LocalCoopFrame { vehicle: 0xB0B0, vehicle_model: model, ..LocalCoopFrame::default() };
        let (seat, n) = s.local_seat(at(9050), &other).unwrap();
        assert_eq!((seat.driver, n), (true, 0));
    }

    #[test]
    fn player_states_go_out_at_their_rate_whatever_the_frame_rate() {
        let t0 = Instant::now();
        for (hz, frame_ms) in [(30u8, 16.667f64), (30, 6.94), (30, 33.3), (60, 16.667), (60, 7.0), (20, 16.667), (45, 11.0)] {
            let (mut due, mut sent, mut ms) = (None::<Instant>, 0u32, 0.0f64);
            while ms < 10_000.0 {
                let now = t0 + Duration::from_micros((ms * 1000.0) as u64);
                if due.is_none_or(|d| now >= d) {
                    due = Some(next_due(due, now, hz));
                    sent += 1;
                }
                ms += frame_ms;
            }
            // Never more than asked; as many as the frames allow.
            let most = (f64::from(hz).min(1000.0 / frame_ms) * 10.0).round() as u32;
            assert!(sent <= most + 1 && sent + most / 20 + 1 >= most, "{hz} Hz at {frame_ms} ms frames: {sent} in 10 s (want {most})");
        }
        // After a stall, no burst: the next one is a whole interval later.
        let late = t0 + Duration::from_secs(5);
        assert_eq!(next_due(Some(t0), late, 30), late + Duration::from_secs_f64(1.0 / 30.0));
        assert_eq!(next_due(None, t0, 30), t0 + Duration::from_secs_f64(1.0 / 30.0));
    }

    #[test]
    fn player_tuning_is_kept_in_range_and_leads_by_the_trip() {
        let t = PlayerTuning { dead_reckoning: false, predict_ms: 9000, blend_ms: 5000, ping_lead_pct: 250, send_hz: 200 }.clamped();
        assert_eq!(t, PlayerTuning { dead_reckoning: false, predict_ms: 500, blend_ms: 1000, ping_lead_pct: 100, send_hz: 60 });
        assert_eq!(PlayerTuning { send_hz: 3, ..PlayerTuning::DEFAULT }.clamped().send_hz, 10);
        assert_eq!(PlayerTuning { send_hz: 0, ..PlayerTuning::DEFAULT }.clamped().send_hz, 0, "0 = as the server asks");
        let d = PlayerTuning::default();
        assert!(d.dead_reckoning && d.send_hz == 0);
        assert_eq!(d.prediction(), interp::Prediction::default());
        // The whole round trip by default, at most MAX_PING_LEAD_MS; nothing before a ping.
        assert_eq!((d.lead_ms(None), d.lead_ms(Some(40)), d.lead_ms(Some(400))), (0.0, 40.0, MAX_PING_LEAD_MS));
        assert_eq!(PlayerTuning { ping_lead_pct: 50, ..d }.lead_ms(Some(40)), 20.0);
        set_player_tuning(PlayerTuning { blend_ms: 60_000, ..d });
        assert_eq!(player_tuning().blend_ms, 1000);
        set_player_tuning(PlayerTuning::DEFAULT);
    }

    #[test]
    fn a_late_snapshot_never_takes_a_player_back_after_an_update() {
        let mut p = RemotePlayer {
            id: 2,
            name: "Ann".into(),
            seq: None,
            track: Track::default(),
            latest: PlayerState::default(),
            drawn: PlayerState::default(),
            last_ms: 0.0,
            ped_ptr: 0,
            actions: None,
            ped_status: None,
            ped_looks: None,
        };
        let at = |x: f32| PlayerState { pos: [x, 0.0, 0.0], vel: [5.0, 0.0, 0.0], ..PlayerState::default() };
        let rec = |shots: u16, looks: Option<u32>| {
            let mut e = Vec::new();
            ext::push(&mut e, ext::TAG_ACTIONS, &ActionState { shots, ..ActionState::default() }.to_bytes());
            if let Some(v) = looks {
                ext::push(&mut e, ext::TAG_PED_LOOKS, &PedLooks { version: v, outfit: 1, items: vec![] }.to_bytes());
            }
            e
        };
        // Updates 10 and 11 (stamped as they reached the server).
        p.take_state(10, &at(0.0), &rec(1, None), 1000.0, None);
        p.take_state(11, &at(0.2), &rec(2, None), 1033.0, None);
        // The snapshot of 1050 carries state 10, arriving late: neither the state nor its
        // actions (one shot fewer) are taken; the track keeps the newer one.
        p.take_state(10, &at(0.0), &rec(1, Some(7)), 1050.0, None);
        assert_eq!((p.seq, p.latest.pos[0], p.actions.unwrap().shots), (Some(11), 0.2, 2));
        assert!(p.ped_looks.is_none());
        assert_eq!(p.track.newest_ms(), Some(1033.0));
        // The snapshot with state 11 again: its records (the looks) are taken, the track is not
        // pushed twice.
        p.take_state(11, &at(0.2), &rec(2, Some(7)), 1100.0, None);
        assert_eq!(p.ped_looks.as_ref().map(|l| l.version), Some(7));
        assert_eq!(p.track.newest_ms(), Some(1033.0));
        // Newer, through either way: taken (seq wraps).
        p.take_state(12, &at(0.4), &rec(3, None), 1066.0, None);
        assert_eq!((p.seq, p.actions.unwrap().shots), (Some(12), 3));
        p.seq = Some(u16::MAX);
        p.take_state(0, &at(0.6), &rec(4, None), 1200.0, None);
        assert_eq!((p.seq, p.actions.unwrap().shots), (Some(0), 4));
    }

    #[test]
    fn world_sync_sets_the_clock_once_then_only_on_changes() {
        let mut ws = WorldSync::default();
        let t0 = Instant::now();
        let w = |h: u8, m: u8, weather: i32| World { hour: h, minute: m, weather };
        let mut run = |srv: World, local: (u8, u8, i32), secs: u64| ws.apply(srv, (local.0, local.1), local.2, t0 + Duration::from_secs(secs));
        // First snapshot: both set.
        assert_eq!(run(w(12, 0, 3), (9, 0, 1), 0), (Some((12, 0)), Some(3)));
        // Normal ticking, game a few minutes off: left alone (setting the clock stutters the game).
        for i in 1..60u64 {
            let m = (i / 2) as u8;
            assert_eq!(run(w(12, m, 3), (12, m.saturating_sub(5), 3), i), (None, None), "tick {i}");
        }
        // Someone changes the time: set straight away.
        assert_eq!(run(w(20, 0, 3), (12, 30, 3), 61).0, Some((20, 0)));
        // Weather change: set straight away.
        assert_eq!(run(w(20, 0, 7), (20, 0, 3), 62).1, Some(7));
        // Drifted far: fixed, but at most every two minutes.
        assert_eq!(run(w(20, 1, 7), (21, 0, 7), 63).0, None);
        assert_eq!(run(w(20, 1, 7), (21, 0, 7), 62 + 120).0, Some((20, 1)));
    }

    #[test]
    fn world_to_screen_projects_ahead_and_drops_behind() {
        let c = world_to_screen([0.0, 20.0, 0.0], [0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 60.0, 1920.0, 1080.0).unwrap();
        assert!((c[0] - 960.0).abs() < 0.5 && (c[1] - 540.0).abs() < 0.5);
        assert!(world_to_screen([0.0, -10.0, 0.0], [0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 60.0, 1920.0, 1080.0).is_none());
    }

    fn frame_at(pos: [f32; 3]) -> LocalCoopFrame {
        LocalCoopFrame { pos, hour: 12, ped_model: 0x1111, ..LocalCoopFrame::default() }
    }

    /// Ticks like the game does (every 16 ms) until `done` is true or `secs` pass.
    fn tick_until(local: &mut LocalCoopFrame, secs: u64, mut done: impl FnMut(&CoopTickActions, &mut LocalCoopFrame) -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < until {
            if let Some(ents) = cars_to_report() {
                local.car_states.retain(|(e, _, _)| ents.contains(e) || *e == local.vehicle);
            }
            let a = tick_network_and_peers(local);
            if done(&a, local) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        false
    }

    /// Four `tides-bots` (server/src/bin/tides-bots.rs) on a server hosted in this process, the
    /// way "Host in Your Game" runs it, watched by this client standing where they roam: every bot
    /// must show up, their cars must be drawn (one copy each) with a bot at the wheel, and drawn
    /// cars must move smoothly. Build the bots first, then run it on its own:
    ///
    /// ```text
    /// cargo +stable-x86_64-pc-windows-msvc build --release -p tides-server --bin tides-bots
    /// cargo +stable-x86_64-pc-windows-msvc test --release --lib coop::tests::four_bots -- --ignored --nocapture
    /// ```
    ///
    /// `TIDES_BOTS_EXTRA="--loss 10 --jitter 30"` gives the bots a bad connection.
    #[test]
    #[ignore = "needs target/release/tides-bots.exe (see above)"]
    fn four_bots_show_up_and_drive_in_your_game() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::process::{Command, Stdio};
        let exe = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/release/tides-bots.exe");
        assert!(exe.is_file(), "build the bots first: {}", exe.display());
        let _ = leave_lobby();
        let _ = take_notices();
        host_lobby_from(test_port(19), "Watcher", test_port(11), false).expect("host in-process");
        let server = current_server().expect("on the server");
        let centre = [-1037.0, -2737.0, 13.8];
        let mut local = frame_at(centre);
        assert!(tick_until(&mut local, 5, |_, _| status().joined), "joined");

        let mut cmd = Command::new(&exe);
        cmd.args(["--server", &server.to_string(), "--count", "4", "--seconds", "14", "--seed", "7", "--quiet"]);
        if test_port(1) != 1 {
            cmd.args(["--local-port", &test_port(1).to_string()]);
        }
        // More options for the bots (e.g. "--loss 10 --jitter 30").
        if let Ok(extra) = std::env::var("TIDES_BOTS_EXTRA") {
            cmd.args(extra.split_whitespace());
        }
        let child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("start tides-bots");

        let mut names = BTreeSet::new();
        let mut most_at_once = 0usize;
        let mut copies: BTreeMap<u16, u64> = BTreeMap::new();
        let mut cars_drawn = BTreeSet::new();
        let mut frames_with_driver = 0u32;
        let mut frames = 0u32;
        let mut controllers: BTreeMap<u16, u16> = BTreeMap::new();
        let mut handovers = 0u32;
        let mut last_pos: BTreeMap<u16, [f32; 3]> = BTreeMap::new();
        let mut biggest_step = 0.0f32;
        let mut snaps = 0u32;
        let mut second_copy_asked = false;
        tick_until(&mut local, 17, |a, _| {
            frames += 1;
            most_at_once = most_at_once.max(a.peers.len());
            for p in &a.peers {
                names.insert(p.name.clone());
            }
            for sp in &a.spawn_cars {
                if copies.contains_key(&sp.vehicle_id) {
                    second_copy_asked = true;
                }
                let ent = 0x5000_0000 + u64::from(sp.vehicle_id) * 0x1000;
                if car_spawned(sp.vehicle_id, sp.model, ent).is_some() {
                    copies.insert(sp.vehicle_id, ent);
                }
            }
            for c in &a.cars {
                cars_drawn.insert(c.vehicle_id);
                if let Some(l) = last_pos.insert(c.vehicle_id, c.pos) {
                    if c.snapped {
                        snaps += 1;
                    } else {
                        biggest_step = biggest_step.max(interp::dist(l, c.pos));
                    }
                }
            }
            if a.peers.iter().any(|p| p.seat_in.is_some_and(|(e, seat)| seat == 0 && a.cars.iter().any(|c| c.entity == e))) {
                frames_with_driver += 1;
            }
            let rt = runtime();
            if let Some(s) = rt.session.as_ref() {
                for c in &s.book.cars {
                    if let Some(old) = controllers.insert(c.id, c.controller)
                        && old != c.controller
                    {
                        handovers += 1;
                    }
                }
                assert!(s.book.entities_unique(), "two cars share one entity");
            }
            false
        });
        let st = status();
        let out = child.wait_with_output().expect("tides-bots finished");
        let _ = leave_lobby();
        let summary = String::from_utf8_lossy(&out.stdout);
        println!("--- tides-bots ({}) ---\n{summary}{}", out.status, String::from_utf8_lossy(&out.stderr));
        println!(
            "--- this client ---\nplayers seen {names:?}, at most {most_at_once} at once\ncars drawn {cars_drawn:?}, copies spawned {}\nframes {frames}, with a bot at the wheel of a drawn car {frames_with_driver}\nhand-overs seen {handovers}, biggest step between two frames {biggest_step:.2} m, snaps {snaps}\n{}",
            copies.len(),
            status_line(&st)
        );
        assert!(names.len() >= 4, "every bot shows up: {names:?}");
        assert!(!cars_drawn.is_empty(), "the bots' cars are drawn");
        assert!(frames_with_driver > 0, "a bot is seen at the wheel");
        assert!(!second_copy_asked, "no car is copied twice");
        assert!(biggest_step < 2.0, "drawn cars move smoothly ({biggest_step} m in one frame)");
    }

    /// The whole client against a real server hosted in this process: join, a test player on foot
    /// and one driving a car (drawn, one copy), your own car registered, a version refusal, and
    /// packets that cannot be read.
    #[test]
    fn coop_session_end_to_end() {
        let _ = leave_lobby();
        let _ = take_notices();
        assert!(!is_active());

        // Host in this process (as "Host in Your Game" does) and join it.
        let shown = host_lobby_from(test_port(12), "Tester", test_port(13), false).expect("host in-process");
        assert!(is_active());
        assert!(!shown.is_empty());
        let mut local = frame_at([100.0, 200.0, 10.0]);
        assert!(tick_until(&mut local, 5, |_, _| status().joined), "joined the in-process server");
        assert_eq!(status().mode, COOP_MODE_HOST);
        assert!(take_notices().iter().any(|n| n.starts_with("Joined")));

        // A test player driving a car near us: drawn as a player, and a car to spawn.
        start_loopback_from([100.0, 200.0, 10.0], 0x2222, 0xCAFE, test_port(14), 0).expect("test player");
        let mut spawned = 0u64;
        let mut seen_seated = false;
        let ok = tick_until(&mut local, 8, |a, _| {
            if spawned != 0 {
                assert!(a.spawn_cars.is_empty(), "a car with a copy is not spawned again");
            }
            for sp in &a.spawn_cars {
                assert_eq!(sp.model, 0xCAFE);
                spawned = 0x7000_0000;
                assert!(car_spawned(sp.vehicle_id, sp.model, spawned).is_some());
                // A second copy is refused.
                assert!(car_spawned(sp.vehicle_id, sp.model, 0x7100_0000).is_none());
            }
            if let Some(p) = a.peers.iter().find(|p| p.name == "LoopbackP2")
                && p.seat_in == Some((spawned, 0))
            {
                seen_seated = true;
            }
            seen_seated && a.cars.iter().any(|c| c.entity == spawned && c.model == 0xCAFE)
        });
        assert!(ok, "the test player's car is drawn with them at the wheel");
        // What their game says comes along through the server: the car's status (which parts
        // are real, the exact steering angle, damage, its driver's controls) and the player's
        // health. The controls come with a recent state, and where a copy driven by them should be.
        let all = vstat::ENGINE | vstat::LIGHTS | vstat::SIREN | vstat::HORN | vstat::STEER | vstat::DAMAGE | vstat::SIREN_STATE | vstat::INPUTS;
        let ok = tick_until(&mut local, 3, |a, _| {
            let car_ok = a.cars.iter().any(|c| {
                c.entity == spawned
                    && c.steering == 38
                    && c.status.is_some_and(|st| st.have == all && st.steer == 0.3 && st.engine < 255)
                    && c.inputs.is_some_and(|(i, age)| (i.throttle - 0.35).abs() < 0.005 && i.steer == 0.3 && age < cars::INPUTS_STALE_MS)
                    && c.now.is_some()
            });
            let peer_ok = a.peers.iter().any(|p| p.name == "LoopbackP2" && p.ped_status.is_some_and(|h| h.max_health == 200.0));
            car_ok && peer_ok
        });
        assert!(ok, "the car's status and the player's health arrive with their states");
        // Players: states sent 30 times a second, passed on at once by the server (the test
        // player's come here as player updates), drawn where they are now.
        let counts = || runtime().session.as_ref().map_or((0, 0), |s| (s.updates_rx, s.states_tx));
        let (rx0, tx0) = counts();
        let t0 = Instant::now();
        tick_until(&mut local, 2, |_, _| false);
        let (rx1, tx1) = counts();
        let secs = t0.elapsed().as_secs_f64();
        let (rx_hz, tx_hz) = ((rx1 - rx0) as f64 / secs, (tx1 - tx0) as f64 / secs);
        assert!((24.0..=36.0).contains(&tx_hz), "own states sent {tx_hz:.1} a second");
        assert!(rx_hz >= 20.0, "the test player's states passed on at once: {rx_hz:.1} a second");
        let st = status();
        assert!(st.players_now && st.player_updates && st.state_hz == DEFAULT_PLAYER_RATE, "{st:?}");
        assert!(status_line(&st).contains("players drawn now") && status_line(&st).contains("30 states/s passed on at once"), "{}", status_line(&st));
        assert_eq!(st.peer_count, 1);
        assert_eq!(st.cars_shown, 1);
        assert_eq!(st.server_players, 2);
        // Drawn smoothly: consecutive frames move a little, never a jump.
        let mut last: Option<[f32; 3]> = None;
        let mut biggest = 0.0f32;
        tick_until(&mut local, 1, |a, _| {
            if let Some(c) = a.cars.first() {
                if let Some(l) = last {
                    biggest = biggest.max(interp::dist(l, c.pos));
                }
                last = Some(c.pos);
            }
            false
        });
        assert!(last.is_some());
        assert!(biggest < 1.0, "the car moves smoothly (largest step {biggest} m in 16 ms)");

        // You get in your own car and drive: registered, then reported as yours; never a copy.
        local.vehicle = 0x6000_0000;
        local.vehicle_model = 0xD00D;
        local.car_states = vec![(local.vehicle, VehicleState { model: 0xD00D, pos: local.pos, ..VehicleState::default() }, VehStatus::default())];
        let ok = tick_until(&mut local, 5, |a, _| {
            assert!(!a.spawn_cars.iter().any(|s| s.model == 0xD00D), "your own car is never copied");
            status().cars_controlled == 1
        });
        assert!(ok, "your car is registered and yours to simulate");
        assert!(is_session_car(0x6000_0000));
        let ok = tick_until(&mut local, 3, |_, _| status().ping_samples >= 3 && status().ping_ms.is_some_and(|p| p < 500));
        assert!(ok, "ping measured from your car's echo: {:?}", status());

        // Name tags project the other player.
        update_camera_cache([100.0, 160.0, 11.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 65.0);
        assert!(!project_peer_nametags(1920.0, 1080.0).is_empty());
        assert!(first_peer_pos().is_some());

        // Leaving removes the copy, never your own car.
        let gone = leave_lobby();
        assert!(gone.contains(&spawned), "{gone:x?}");
        assert!(!gone.contains(&0x6000_0000));
        assert!(!is_active());
        let _ = take_notices();

        // A server of another version: turned away with the version message.
        let fake = UdpSocket::bind(("127.0.0.1", test_port(15))).expect("fake server");
        fake.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let fake_addr = fake.local_addr().unwrap();
        join_lobby_from(&fake_addr.to_string(), "Tester", test_port(16)).expect("join");
        let mut local = frame_at([0.0; 3]);
        let mut buf = [0u8; 2048];
        let ok = tick_until(&mut local, 5, |_, _| {
            if let Ok((n, src)) = fake.recv_from(&mut buf)
                && matches!(Packet::decode(&buf[..n]), Ok(Packet::Hello(_)))
            {
                let _ = fake.send_to(&Packet::Kick(DisconnectReason::VersionMismatch).encode(), src);
            }
            !is_active()
        });
        assert!(ok, "the refusal ends the session");
        assert_eq!(take_notices(), vec![VERSION_MISMATCH_TEXT.to_owned()]);

        // A server whose v2 packets cannot be read by this build: the same message.
        join_lobby_from(&fake_addr.to_string(), "Tester", test_port(17)).expect("join");
        let ok = tick_until(&mut local, 5, |_, _| {
            if let Ok((_, src)) = fake.recv_from(&mut buf) {
                let mut junk = vec![b'M', b'Y', b'C', b'P', COOP_PROTO_VER, PKT_WELCOME];
                junk.extend_from_slice(&[1, 2, 3]);
                let _ = fake.send_to(&junk, src);
            }
            !is_active()
        });
        assert!(ok, "unreadable packets end the session");
        assert_eq!(take_notices(), vec![VERSION_MISMATCH_TEXT.to_owned()]);

        // An old (v1) server: the v1 probe finds it out.
        join_lobby_from(&fake_addr.to_string(), "Tester", test_port(18)).expect("join");
        let ok = tick_until(&mut local, 6, |_, _| {
            if let Ok((n, src)) = fake.recv_from(&mut buf)
                && let Some(old) = v1::CoopPacket::decode(&buf[..n])
                && old.kind == v1::PKT_HELLO
            {
                let reply = v1::CoopPacket { kind: v1::PKT_STATE, peer_id: 77, name: "Old".into(), ..v1::CoopPacket::default() };
                let _ = fake.send_to(&reply.encode(), src);
            }
            !is_active()
        });
        assert!(ok, "an old server is recognised");
        assert_eq!(take_notices(), vec![VERSION_MISMATCH_TEXT.to_owned()]);
        let _ = leave_lobby();
    }
}


#[cfg(all(test, windows))]
mod start_server_live {
    /// Opt-in: `cargo test --release --lib start_server_live -- --ignored` starts target/release/tides-server.exe on 21987.
    #[test]
    #[ignore]
    fn starts_the_built_server_detached() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("release");
        assert_eq!(super::start_local_server(&dir, 21987), Ok(true));
        for _ in 0..50 {
            if std::net::UdpSocket::bind(("0.0.0.0", 21987)).is_err() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("the server never took port 21987");
    }
}
