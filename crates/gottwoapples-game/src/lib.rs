//! Shared fast, syscall-free game access library for GotTwoApples MP.
//!
//! Designed against `docs/research/mp2/s5-perf.md` to eliminate per-read
//! `ReadProcessMemory` and `VirtualQuery` syscalls on the game thread:
//!
//! - [`mem`]: Two-tier safe memory reader — Tier 1 bounds-checked direct reads
//!   over [`mem::PoolSlab`] and [`mem::ImageSlab`], plus Tier 2 VEH-guarded
//!   Win64 leaf-function assembly probes ([`mem::veh_read`],
//!   [`mem::veh_read_bytes`], [`mem::veh_write`], [`mem::veh_write_bytes`]).
//! - [`rva`]: Runtime `rvas.json` loader and typed [`rva::RvaTable`] with
//!   generic `get(key) -> Option<u64>` lookup.
//! - [`pools`]: Vehicle, ped, and object pool slabs with per-frame pointer
//!   re-validation, liveness + generation checks, incremental N-slots/frame
//!   scanning ([`pools::PoolIndex`]), flat slot-indexed tables, and O(1)
//!   [`pools::SlotBitset`] membership tests.
//! - [`entity`]: Plain entity transform/position/heading reads over pool slabs
//!   plus game-thread-only native helpers guarded by [`entity::GameThread`].
//! - [`budget`]: Three-tier [`budget::FrameBudget`] and per-section timing ring
//!   buffers with p50/p95/p99 percentile statistics ([`budget::TimingRing`],
//!   [`budget::SectionTimers`]).

pub mod blips;
pub mod budget;
pub mod camera;
pub mod crash_guards;
pub mod entity;
pub mod env;
pub mod mem;
pub mod missions;
pub mod ped;
pub mod pools;
pub mod population;
pub mod probe;
pub mod rva;
pub mod vehicle;
pub mod waypoint;
pub mod weather_names;
