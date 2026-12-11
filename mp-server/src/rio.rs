// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows Winsock Registered I/O (RIO) batched UDP receive + transmit fast-path.
//!
//! Uses pre-registered pinned memory buffers and deferred request batching (`RIO_MSG_DEFER` +
//! `RIO_MSG_COMMIT_ONLY`) for both `RIOReceiveEx` and `RIOSendEx`, reducing kernel transitions
//! from one syscall per datagram (~114k/s at 64 players) to one commit per burst (~2k/s).
//!
//! Falls back transparently to standard `UdpSocket` if RIO initialization fails or when the
//! multi-thread WebSocket bridge mode is active.

#![cfg(windows)]

use std::ffi::c_void;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::windows::io::{AsRawSocket, FromRawSocket, RawSocket};
use std::ptr;
use std::time::Duration;

use gottwoapples_mp_proto::MAX_PACKET_SIZE;

use crate::intake::BurstCoalescer;

const AF_INET: i32 = 2;
const SOCK_DGRAM: i32 = 2;
const IPPROTO_UDP: i32 = 17;
const WSA_FLAG_OVERLAPPED: u32 = 0x01;
const WSA_FLAG_REGISTERED_IO: u32 = 0x100;
const INVALID_SOCKET: usize = usize::MAX;
const SOCKET_ERROR: i32 = -1;

const SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER: u32 = 0xC800_0024;
const RIO_EVENT_COMPLETION: u32 = 1;
const RIO_MSG_DEFER: u32 = 0x0000_0002;
const RIO_MSG_COMMIT_ONLY: u32 = 0x0000_0008;
const RIO_INVALID_BUFFERID: *mut c_void = 0xFFFF_FFFFusize as *mut c_void;
const RIO_CORRUPT_CQ: u32 = 0xFFFF_FFFF;

/// Pre-posted RX datagram slots (`256 * 1216 B = 304 KiB`).
const RX_SLOTS: usize = 256;
/// Batch size for committing re-posted RX slots (keeps 224..=256 RX slots always posted while
/// cutting RX commit syscalls by 32x).
const RX_COMMIT_BATCH: usize = 32;
/// Pre-registered TX datagram slots (`1024 * 1216 B = 1.2 MiB`).
const TX_SLOTS: usize = 1024;
/// Auto-commit TX batch size during large fan-outs.
const AUTO_COMMIT_BATCH: usize = 256;
/// Exact byte size of Windows `SOCKADDR_INET` union (`sizeof(SOCKADDR_IN6)`).
const SOCKADDR_INET_SIZE: usize = 28;
/// Padded per-slot data stride (16-byte aligned, >= `MAX_PACKET_SIZE = 1200`).
const DATA_SLOT_STRIDE: usize = 1216;
/// Minimum wire bytes forwarded to coalescer.
const MIN_WIRE_BYTES: usize = 5;

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const WSAID_MULTIPLE_RIO: Guid = Guid {
    data1: 0x8509_E081,
    data2: 0x96DD,
    data3: 0x4005,
    data4: [0xB1, 0x65, 0x9E, 0x2E, 0xE8, 0xC7, 0x9E, 0x3F],
};

#[repr(C)]
struct SockAddrIn {
    sin_family: u16,
    sin_port: u16,
    sin_addr: [u8; 4],
    sin_zero: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RioBuf {
    buffer_id: *mut c_void,
    offset: u32,
    length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RioResult {
    status: i32,
    bytes_transferred: u32,
    socket_context: u64,
    request_context: u64,
}

/// Exact 32-byte x64 layout of Windows `RIO_NOTIFICATION_COMPLETION` with `Type = RIO_EVENT_COMPLETION`.
#[repr(C)]
struct RioNotificationCompletionEvent {
    ty: u32,
    event_handle: *mut c_void,
    notify_reset: i32,
    _union_tail_pad: usize,
}

type RioBufferId = *mut c_void;
type RioCq = *mut c_void;
type RioRq = *mut c_void;

type FnRioReceiveEx = unsafe extern "system" fn(
    socket_queue: RioRq,
    p_data: *const RioBuf,
    data_buffer_count: u32,
    p_local_address: *const RioBuf,
    p_remote_address: *const RioBuf,
    p_control_context: *const RioBuf,
    p_flags: *const RioBuf,
    flags: u32,
    request_context: *mut c_void,
) -> i32;

type FnRioSendEx = unsafe extern "system" fn(
    socket_queue: RioRq,
    p_data: *const RioBuf,
    data_buffer_count: u32,
    p_local_address: *const RioBuf,
    p_remote_address: *const RioBuf,
    p_control_context: *const RioBuf,
    p_flags: *const RioBuf,
    flags: u32,
    request_context: *mut c_void,
) -> i32;

type FnRioCloseCompletionQueue = unsafe extern "system" fn(cq: RioCq);
type FnRioCreateCompletionQueue = unsafe extern "system" fn(
    queue_size: u32,
    notification_completion: *mut RioNotificationCompletionEvent,
) -> RioCq;
type FnRioCreateRequestQueue = unsafe extern "system" fn(
    socket: usize,
    max_outstanding_receive: u32,
    max_receive_data_buffers: u32,
    max_outstanding_send: u32,
    max_send_data_buffers: u32,
    receive_cq: RioCq,
    send_cq: RioCq,
    socket_context: *mut c_void,
) -> RioRq;
type FnRioDequeueCompletion =
    unsafe extern "system" fn(cq: RioCq, array: *mut RioResult, array_size: u32) -> u32;
type FnRioDeregisterBuffer = unsafe extern "system" fn(buffer_id: RioBufferId);
type FnRioNotify = unsafe extern "system" fn(cq: RioCq) -> i32;
type FnRioRegisterBuffer =
    unsafe extern "system" fn(data_buffer: *mut u8, data_length: u32) -> RioBufferId;

#[repr(C)]
struct RioExtensionFunctionTable {
    cb_size: u32,
    rio_receive: *const c_void,
    rio_receive_ex: Option<FnRioReceiveEx>,
    rio_send: *const c_void,
    rio_send_ex: Option<FnRioSendEx>,
    rio_close_completion_queue: Option<FnRioCloseCompletionQueue>,
    rio_create_completion_queue: Option<FnRioCreateCompletionQueue>,
    rio_create_request_queue: Option<FnRioCreateRequestQueue>,
    rio_dequeue_completion: Option<FnRioDequeueCompletion>,
    rio_deregister_buffer: Option<FnRioDeregisterBuffer>,
    rio_notify: Option<FnRioNotify>,
    rio_register_buffer: Option<FnRioRegisterBuffer>,
    rio_resize_completion_queue: *const c_void,
    rio_resize_request_queue: *const c_void,
}

impl Default for RioExtensionFunctionTable {
    fn default() -> Self {
        Self {
            cb_size: std::mem::size_of::<Self>() as u32,
            rio_receive: ptr::null(),
            rio_receive_ex: None,
            rio_send: ptr::null(),
            rio_send_ex: None,
            rio_close_completion_queue: None,
            rio_create_completion_queue: None,
            rio_create_request_queue: None,
            rio_dequeue_completion: None,
            rio_deregister_buffer: None,
            rio_notify: None,
            rio_register_buffer: None,
            rio_resize_completion_queue: ptr::null(),
            rio_resize_request_queue: ptr::null(),
        }
    }
}

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn WSASocketW(
        af: i32,
        ty: i32,
        protocol: i32,
        lp_protocol_info: *mut c_void,
        g: u32,
        dw_flags: u32,
    ) -> usize;
    fn bind(s: usize, name: *const SockAddrIn, namelen: i32) -> i32;
    fn closesocket(s: usize) -> i32;
    fn WSAIoctl(
        s: usize,
        dw_io_control_code: u32,
        lpv_in_buffer: *const c_void,
        cb_in_buffer: u32,
        lpv_out_buffer: *mut c_void,
        cb_out_buffer: u32,
        lpcb_bytes_returned: *mut u32,
        lp_overlapped: *mut c_void,
        lp_completion_routine: *mut c_void,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(
        lp_event_attributes: *mut c_void,
        b_manual_reset: i32,
        b_initial_state: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
}

/// Binds an IPv4 UDP socket with `WSA_FLAG_REGISTERED_IO` and attaches [`RioUdp`] for
/// batched RX+TX. Falls back cleanly to a standard [`UdpSocket`] if RIO is unavailable.
pub fn bind_rio_ipv4(port: u16) -> io::Result<(UdpSocket, Option<RioUdp>)> {
    // Ensure Rust std's Winsock initialization (`WSAStartup`) has run before raw WSASocketW.
    let _ = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0));

    let raw = unsafe {
        WSASocketW(
            AF_INET,
            SOCK_DGRAM,
            IPPROTO_UDP,
            ptr::null_mut(),
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_REGISTERED_IO,
        )
    };
    if raw == INVALID_SOCKET {
        let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
        return Ok((sock, None));
    }

    let sa = SockAddrIn {
        sin_family: AF_INET as u16,
        sin_port: port.to_be(),
        sin_addr: Ipv4Addr::UNSPECIFIED.octets(),
        sin_zero: [0; 8],
    };
    let rc = unsafe { bind(raw, &sa, std::mem::size_of::<SockAddrIn>() as i32) };
    if rc == SOCKET_ERROR {
        let err = io::Error::last_os_error();
        unsafe {
            let _ = closesocket(raw);
        }
        return Err(err);
    }

    // SAFETY: `raw` is a newly created, bound WinSock UDP handle now owned by `UdpSocket`.
    let sock = unsafe { UdpSocket::from_raw_socket(raw as RawSocket) };
    // Apply SO_SNDBUF / SO_RCVBUF / SIO_UDP_CONNRESET BEFORE creating the RIO request queue.
    crate::tune_udp_socket(&sock);
    match RioUdp::new(&sock) {
        Some(rio) => Ok((sock, Some(rio))),
        None => {
            // Re-bind a normal non-RIO socket if RIO setup failed partway.
            let actual_port = sock.local_addr().map_or(port, |a| a.port());
            drop(sock);
            let normal = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, actual_port))?;
            Ok((normal, None))
        }
    }
}

/// Single-threaded batched UDP receiver + transmitter backed by Winsock Registered I/O.
///
/// Must be dropped BEFORE the associated [`UdpSocket`] is closed.
pub struct RioUdp {
    receive_ex: FnRioReceiveEx,
    send_ex: FnRioSendEx,
    dequeue_completion: FnRioDequeueCompletion,
    notify: FnRioNotify,
    close_cq: FnRioCloseCompletionQueue,
    deregister_buf: FnRioDeregisterBuffer,
    rx_event: *mut c_void,
    rx_cq: RioCq,
    tx_cq: RioCq,
    rq: RioRq,
    rx_data_id: RioBufferId,
    rx_addr_id: RioBufferId,
    tx_data_id: RioBufferId,
    tx_addr_id: RioBufferId,
    rx_data_buf: Box<[u8]>,
    rx_addr_buf: Box<[u8]>,
    tx_data_buf: Box<[u8]>,
    tx_addr_buf: Box<[u8]>,
    tx_free_slots: Vec<u16>,
    rx_deferred: usize,
    tx_deferred: usize,
    tx_in_flight: usize,
}

// SAFETY: `RioUdp` is constructed during server bind and moved once to the single `g2a-mp-server`
// thread where all RX/TX/drop calls execute exclusively.
unsafe impl Send for RioUdp {}

impl RioUdp {
    fn new(sock: &UdpSocket) -> Option<Self> {
        let raw = sock.as_raw_socket() as usize;
        let mut table = RioExtensionFunctionTable::default();
        let mut guid = WSAID_MULTIPLE_RIO;
        let mut bytes_ret: u32 = 0;

        let rc = unsafe {
            WSAIoctl(
                raw,
                SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER,
                (&mut guid as *mut Guid).cast(),
                std::mem::size_of::<Guid>() as u32,
                (&mut table as *mut RioExtensionFunctionTable).cast(),
                std::mem::size_of::<RioExtensionFunctionTable>() as u32,
                &mut bytes_ret,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if rc != 0 {
            return None;
        }

        let receive_ex = table.rio_receive_ex?;
        let send_ex = table.rio_send_ex?;
        let close_cq = table.rio_close_completion_queue?;
        let create_cq = table.rio_create_completion_queue?;
        let create_rq = table.rio_create_request_queue?;
        let dequeue_completion = table.rio_dequeue_completion?;
        let deregister_buf = table.rio_deregister_buffer?;
        let notify = table.rio_notify?;
        let register_buf = table.rio_register_buffer?;

        let rx_event = unsafe { CreateEventW(ptr::null_mut(), 1, 0, ptr::null()) };
        if rx_event.is_null() {
            return None;
        }

        let mut rx_data_buf = vec![0u8; RX_SLOTS * DATA_SLOT_STRIDE].into_boxed_slice();
        let mut rx_addr_buf = vec![0u8; RX_SLOTS * SOCKADDR_INET_SIZE].into_boxed_slice();
        let mut tx_data_buf = vec![0u8; TX_SLOTS * DATA_SLOT_STRIDE].into_boxed_slice();
        let mut tx_addr_buf = vec![0u8; TX_SLOTS * SOCKADDR_INET_SIZE].into_boxed_slice();

        let reg = |buf: &mut [u8]| -> Option<RioBufferId> {
            let id = unsafe { register_buf(buf.as_mut_ptr(), buf.len() as u32) };
            if id == RIO_INVALID_BUFFERID || id.is_null() {
                None
            } else {
                Some(id)
            }
        };

        let Some(rx_data_id) = reg(&mut rx_data_buf) else {
            unsafe { CloseHandle(rx_event) };
            return None;
        };
        let Some(rx_addr_id) = reg(&mut rx_addr_buf) else {
            unsafe {
                deregister_buf(rx_data_id);
                CloseHandle(rx_event);
            }
            return None;
        };
        let Some(tx_data_id) = reg(&mut tx_data_buf) else {
            unsafe {
                deregister_buf(rx_addr_id);
                deregister_buf(rx_data_id);
                CloseHandle(rx_event);
            }
            return None;
        };
        let Some(tx_addr_id) = reg(&mut tx_addr_buf) else {
            unsafe {
                deregister_buf(tx_data_id);
                deregister_buf(rx_addr_id);
                deregister_buf(rx_data_id);
                CloseHandle(rx_event);
            }
            return None;
        };

        let mut notif = RioNotificationCompletionEvent {
            ty: RIO_EVENT_COMPLETION,
            event_handle: rx_event,
            notify_reset: 1,
            _union_tail_pad: 0,
        };
        let rx_cq = unsafe { create_cq((RX_SLOTS * 2) as u32, &mut notif) };
        let tx_cq = unsafe { create_cq((TX_SLOTS * 2) as u32, ptr::null_mut()) };
        if rx_cq.is_null() || tx_cq.is_null() {
            unsafe {
                if !rx_cq.is_null() {
                    close_cq(rx_cq);
                }
                if !tx_cq.is_null() {
                    close_cq(tx_cq);
                }
                deregister_buf(tx_addr_id);
                deregister_buf(tx_data_id);
                deregister_buf(rx_addr_id);
                deregister_buf(rx_data_id);
                CloseHandle(rx_event);
            }
            return None;
        }

        let rq = unsafe {
            create_rq(
                raw,
                RX_SLOTS as u32,
                1,
                TX_SLOTS as u32,
                1,
                rx_cq,
                tx_cq,
                ptr::null_mut(),
            )
        };
        if rq.is_null() {
            unsafe {
                close_cq(tx_cq);
                close_cq(rx_cq);
                deregister_buf(tx_addr_id);
                deregister_buf(tx_data_id);
                deregister_buf(rx_addr_id);
                deregister_buf(rx_data_id);
                CloseHandle(rx_event);
            }
            return None;
        }

        let me = Self {
            receive_ex,
            send_ex,
            dequeue_completion,
            notify,
            close_cq,
            deregister_buf,
            rx_event,
            rx_cq,
            tx_cq,
            rq,
            rx_data_id,
            rx_addr_id,
            tx_data_id,
            tx_addr_id,
            rx_data_buf,
            rx_addr_buf,
            tx_data_buf,
            tx_addr_buf,
            tx_free_slots: (0..TX_SLOTS as u16).rev().collect(),
            rx_deferred: 0,
            tx_deferred: 0,
            tx_in_flight: 0,
        };

        // Pre-post all RX slots in one batched commit.
        for slot in 0..RX_SLOTS {
            me.post_rx_slot(slot, RIO_MSG_DEFER);
        }
        me.commit_rx();

        Some(me)
    }

    #[inline]
    fn post_rx_slot(&self, slot: usize, flags: u32) {
        let data_rio = RioBuf {
            buffer_id: self.rx_data_id,
            offset: (slot * DATA_SLOT_STRIDE) as u32,
            length: (MAX_PACKET_SIZE + 1) as u32,
        };
        let addr_rio = RioBuf {
            buffer_id: self.rx_addr_id,
            offset: (slot * SOCKADDR_INET_SIZE) as u32,
            length: SOCKADDR_INET_SIZE as u32,
        };
        unsafe {
            let _ = (self.receive_ex)(
                self.rq,
                &data_rio,
                1,
                ptr::null(),
                &addr_rio,
                ptr::null(),
                ptr::null(),
                flags,
                slot as *mut c_void,
            );
        }
    }

    #[inline]
    fn commit_rx(&self) {
        unsafe {
            let _ = (self.receive_ex)(
                self.rq,
                ptr::null(),
                0,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                RIO_MSG_COMMIT_ONLY,
                ptr::null_mut(),
            );
        }
    }

    /// Drains up to `max_pkts` completed RX datagrams in user space into `coalescer`, re-posting
    /// all consumed RX slots in a single commit. Returns the number of completions processed.
    pub fn drain_rx(&mut self, coalescer: &mut BurstCoalescer, max_pkts: usize) -> usize {
        let mut results = [RioResult::default(); 64];
        let mut total = 0usize;
        let mut reposted = 0usize;

        while total < max_pkts {
            let want = (max_pkts - total).min(results.len()) as u32;
            let n = unsafe { (self.dequeue_completion)(self.rx_cq, results.as_mut_ptr(), want) };
            if n == 0 || n == RIO_CORRUPT_CQ {
                break;
            }
            let count = n as usize;
            for res in &results[..count] {
                let slot = res.request_context as usize;
                if slot >= RX_SLOTS {
                    continue;
                }
                if res.status == 0 {
                    let len = res.bytes_transferred as usize;
                    if (MIN_WIRE_BYTES..=MAX_PACKET_SIZE).contains(&len) {
                        let a_off = slot * SOCKADDR_INET_SIZE;
                        let family = u16::from_ne_bytes([
                            self.rx_addr_buf[a_off],
                            self.rx_addr_buf[a_off + 1],
                        ]);
                        if family == AF_INET as u16 {
                            let port = u16::from_be_bytes([
                                self.rx_addr_buf[a_off + 2],
                                self.rx_addr_buf[a_off + 3],
                            ]);
                            let ip = Ipv4Addr::new(
                                self.rx_addr_buf[a_off + 4],
                                self.rx_addr_buf[a_off + 5],
                                self.rx_addr_buf[a_off + 6],
                                self.rx_addr_buf[a_off + 7],
                            );
                            let d_off = slot * DATA_SLOT_STRIDE;
                            coalescer.push_slice(
                                SocketAddr::V4(SocketAddrV4::new(ip, port)),
                                &self.rx_data_buf[d_off..d_off + len],
                            );
                        }
                    }
                }
                self.post_rx_slot(slot, RIO_MSG_DEFER);
                reposted += 1;
            }
            total += count;
            if count < want as usize {
                break;
            }
        }

        if reposted > 0 {
            self.rx_deferred += reposted;
            if self.rx_deferred >= RX_COMMIT_BATCH {
                self.commit_rx();
                self.rx_deferred = 0;
            }
        }
        total
    }

    /// Waits up to `timeout` for an RX completion using `RIONotify` + `WaitForSingleObject`.
    #[inline]
    pub fn wait_rx(&mut self, timeout: Duration) {
        if self.rx_deferred > 0 {
            self.commit_rx();
            self.rx_deferred = 0;
        }
        let rc = unsafe { (self.notify)(self.rx_cq) };
        if rc == 0 {
            let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            unsafe {
                let _ = WaitForSingleObject(self.rx_event, ms.max(1));
            }
        }
    }

    #[inline]
    fn reap_tx(&mut self) -> usize {
        if self.tx_in_flight == 0 {
            return 0;
        }
        let mut results = [RioResult::default(); 64];
        let mut total = 0usize;
        loop {
            let n = unsafe {
                (self.dequeue_completion)(self.tx_cq, results.as_mut_ptr(), results.len() as u32)
            };
            if n == 0 || n == RIO_CORRUPT_CQ {
                break;
            }
            let count = n as usize;
            for res in &results[..count] {
                let slot = res.request_context as u16;
                if usize::from(slot) < TX_SLOTS {
                    self.tx_free_slots.push(slot);
                }
            }
            self.tx_in_flight = self.tx_in_flight.saturating_sub(count);
            total += count;
            if count < results.len() {
                break;
            }
        }
        total
    }

    /// Queues one IPv4 UDP datagram in user space (`RIO_MSG_DEFER`).
    #[inline]
    pub fn enqueue_tx(&mut self, addr: SocketAddrV4, bytes: &[u8]) -> bool {
        if bytes.is_empty() || bytes.len() > MAX_PACKET_SIZE {
            return false;
        }
        if self.tx_free_slots.is_empty() {
            self.flush_tx();
            if self.tx_free_slots.is_empty() {
                for _ in 0..16 {
                    if self.reap_tx() > 0 {
                        break;
                    }
                    std::hint::spin_loop();
                }
                if self.tx_free_slots.is_empty() {
                    return false;
                }
            }
        }

        let slot = self.tx_free_slots.pop().unwrap();
        let slot_idx = usize::from(slot);
        let data_off = slot_idx * DATA_SLOT_STRIDE;
        self.tx_data_buf[data_off..data_off + bytes.len()].copy_from_slice(bytes);

        let addr_off = slot_idx * SOCKADDR_INET_SIZE;
        let addr_slice = &mut self.tx_addr_buf[addr_off..addr_off + SOCKADDR_INET_SIZE];
        addr_slice.fill(0);
        addr_slice[0..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
        addr_slice[2..4].copy_from_slice(&addr.port().to_be_bytes());
        addr_slice[4..8].copy_from_slice(&addr.ip().octets());

        let data_rio = RioBuf {
            buffer_id: self.tx_data_id,
            offset: data_off as u32,
            length: bytes.len() as u32,
        };
        let addr_rio = RioBuf {
            buffer_id: self.tx_addr_id,
            offset: addr_off as u32,
            length: SOCKADDR_INET_SIZE as u32,
        };

        let ok = unsafe {
            (self.send_ex)(
                self.rq,
                &data_rio,
                1,
                ptr::null(),
                &addr_rio,
                ptr::null(),
                ptr::null(),
                RIO_MSG_DEFER,
                usize::from(slot) as *mut c_void,
            )
        };
        if ok == 0 {
            self.tx_free_slots.push(slot);
            return false;
        }

        self.tx_deferred += 1;
        self.tx_in_flight += 1;
        if self.tx_deferred >= AUTO_COMMIT_BATCH {
            self.flush_tx();
        }
        true
    }

    /// Commits all deferred sends in a single kernel transition (`RIO_MSG_COMMIT_ONLY`) and
    /// reaps completed TX slots in user space.
    #[inline]
    pub fn flush_tx(&mut self) {
        if self.tx_deferred > 0 {
            unsafe {
                let _ = (self.send_ex)(
                    self.rq,
                    ptr::null(),
                    0,
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    RIO_MSG_COMMIT_ONLY,
                    ptr::null_mut(),
                );
            }
            self.tx_deferred = 0;
        }
        self.reap_tx();
    }
}

impl Drop for RioUdp {
    fn drop(&mut self) {
        self.flush_tx();
        for _ in 0..64 {
            if self.tx_in_flight == 0 {
                break;
            }
            self.reap_tx();
            std::thread::yield_now();
        }
        unsafe {
            (self.close_cq)(self.tx_cq);
            (self.close_cq)(self.rx_cq);
            (self.deregister_buf)(self.tx_addr_id);
            (self.deregister_buf)(self.tx_data_id);
            (self.deregister_buf)(self.rx_addr_id);
            (self.deregister_buf)(self.rx_data_id);
            let _ = CloseHandle(self.rx_event);
        }
    }
}
