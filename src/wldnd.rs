//! Native Wayland drag and drop.
//!
//! The windowing library used by egui (winit 0.30) can neither receive dropped files nor start a
//! drag on Wayland. This module does both with the `wl_data_device` protocol: a helper thread
//! opens its **own event queue on the already existing Wayland connection** (the display pointer
//! comes from `raw-window-handle`) and
//!
//! * accepts `text/uri-list` offers dropped on any window of this program and hands the paths to
//!   the GUI ([`take_drops`], [`hovering`]);
//! * starts a drag with a `text/uri-list` of already extracted files ([`start_drag`]), using the
//!   serial of the last button press that its own `wl_pointer` saw.
//!
//! On other systems (and on X11, where winit handles drops itself) every function is a no-op.
use std::path::PathBuf;

#[cfg(not(target_os = "linux"))]
pub fn init(_cc: &eframe::CreationContext<'_>) {}
#[cfg(not(target_os = "linux"))]
pub fn take_drops() -> Vec<Vec<PathBuf>> {
    vec![]
}
#[cfg(not(target_os = "linux"))]
pub fn hovering() -> bool {
    false
}
#[cfg(not(target_os = "linux"))]
pub fn dragging() -> bool {
    false
}
#[cfg(not(target_os = "linux"))]
pub fn start_drag(_paths: Vec<PathBuf>) {}
/// Last position of a drag over the window; always `None` without Wayland support.
#[cfg(not(target_os = "linux"))]
pub fn pos() -> Option<(f32, f32)> {
    None
}
#[cfg(not(target_os = "linux"))]
pub fn available() -> bool {
    false
}

/// Percent-encoded `file://` lines of the `text/uri-list` format (RFC 2483).
pub fn uri_list(paths: &[PathBuf]) -> String {
    let mut s = String::new();
    for p in paths {
        s.push_str("file://");
        for b in p.to_string_lossy().bytes() {
            if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
                s.push(b as char);
            } else {
                s.push_str(&format!("%{b:02X}"));
            }
        }
        s.push_str("\r\n");
    }
    s
}

/// Paths of the `file://` lines of a `text/uri-list` (comments and other schemes are skipped).
pub fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    let mut out = vec![];
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("file://") else { continue };
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        let b = rest.as_bytes();
        let mut v = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                if let Some(x) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    v.push(x);
                    i += 3;
                    continue;
                }
            }
            v.push(b[i]);
            i += 1;
        }
        out.push(PathBuf::from(String::from_utf8_lossy(&v).to_string()));
    }
    out
}

#[cfg(target_os = "linux")]
pub use imp::{available, dragging, hovering, init, pos, start_drag, take_drops};

#[cfg(target_os = "linux")]
mod imp {
    use super::{parse_uri_list, uri_list};
    use std::io::{Read, Write};
    use std::os::fd::{AsFd, FromRawFd, OwnedFd};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use wayland_backend::client::{Backend, ObjectId};
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
    use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
    use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
    use wayland_client::protocol::wl_data_source::{self, WlDataSource};
    use wayland_client::protocol::wl_pointer::{self, WlPointer};
    use wayland_client::protocol::wl_registry::WlRegistry;
    use wayland_client::protocol::wl_seat::{self, WlSeat};
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, event_created_child};

    const MIME: &str = "text/uri-list";

    /// State shared between the GUI thread and the Wayland thread.
    struct Shared {
        drops: Mutex<Vec<Vec<PathBuf>>>,
        hover: AtomicBool,
        /// Latest drag position (surface coordinates) as the bits of two `f32`, x in the high half.
        pos: std::sync::atomic::AtomicU64,
        dragging: AtomicBool,
        cmd: Mutex<Sender<Vec<PathBuf>>>,
        ctx: eframe::egui::Context,
    }
    static SHARED: OnceLock<Shared> = OnceLock::new();

    /// Start the helper thread when the program runs on Wayland (does nothing otherwise).
    pub fn init(cc: &eframe::CreationContext<'_>) {
        use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
        let (Ok(dh), Ok(wh)) = (cc.display_handle(), cc.window_handle()) else { return };
        let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) = (dh.as_raw(), wh.as_raw()) else { return };
        let (display, surface) = (d.display.as_ptr() as usize, w.surface.as_ptr() as usize);
        let (tx, rx) = channel();
        let shared = Shared { drops: Mutex::new(vec![]), hover: AtomicBool::new(false), pos: std::sync::atomic::AtomicU64::new(u64::MAX), dragging: AtomicBool::new(false), cmd: Mutex::new(tx), ctx: cc.egui_ctx.clone() };
        if SHARED.set(shared).is_err() {
            return;
        }
        std::thread::Builder::new()
            .name("wayland-dnd".into())
            .spawn(move || {
                if let Err(e) = run(display, surface, rx) {
                    eprintln!("wayland drag and drop is not available: {e}");
                }
            })
            .ok();
    }

    /// True when drag and drop through this module is possible (Wayland session).
    pub fn available() -> bool {
        SHARED.get().is_some()
    }
    /// Lists of paths dropped since the last call.
    pub fn take_drops() -> Vec<Vec<PathBuf>> {
        SHARED.get().map(|s| std::mem::take(&mut *s.drops.lock().unwrap())).unwrap_or_default()
    }
    /// A drag from another program is currently over one of our windows.
    pub fn hovering() -> bool {
        SHARED.get().map(|s| s.hover.load(Ordering::Relaxed)).unwrap_or(false)
    }
    /// A drag started by [`start_drag`] is running.
    /// Last known position of a drag over our windows in logical (egui point) coordinates, `None`
    /// if there has been none. Stays valid after the drop so the drop can be placed.
    pub fn pos() -> Option<(f32, f32)> {
        let v = SHARED.get()?.pos.load(Ordering::Relaxed);
        if v == u64::MAX {
            return None;
        }
        Some((f32::from_bits((v >> 32) as u32), f32::from_bits(v as u32)))
    }

    fn set_pos(x: f64, y: f64) {
        if let Some(s) = SHARED.get() {
            s.pos.store(((x as f32).to_bits() as u64) << 32 | (y as f32).to_bits() as u64, Ordering::Relaxed);
        }
    }

    pub fn dragging() -> bool {
        SHARED.get().map(|s| s.dragging.load(Ordering::Relaxed)).unwrap_or(false)
    }
    /// Start dragging these files out of the main window (the left button must still be down).
    pub fn start_drag(paths: Vec<PathBuf>) {
        if let Some(s) = SHARED.get() {
            let _ = s.cmd.lock().unwrap().send(paths);
        }
    }

    fn wake() {
        if let Some(s) = SHARED.get() {
            s.ctx.request_repaint();
        }
    }

    struct St {
        manager: WlDataDeviceManager,
        device: Option<WlDataDevice>,
        pointer: Option<WlPointer>,
        serial: u32,
        origin: WlSurface,
        mimes: std::collections::HashMap<ObjectId, Vec<String>>,
        offer: Option<WlDataOffer>,
        source: Option<(WlDataSource, Vec<u8>, Instant)>,
    }

    impl St {
        fn begin_drag(&mut self, paths: Vec<PathBuf>, qh: &QueueHandle<St>) {
            let Some(dev) = &self.device else { return };
            if self.source.is_some() || self.serial == 0 {
                return;
            }
            let src = self.manager.create_data_source(qh, ());
            src.offer(MIME.to_string());
            src.set_actions(DndAction::Copy);
            dev.start_drag(Some(&src), &self.origin, None, self.serial);
            self.source = Some((src, uri_list(&paths).into_bytes(), Instant::now()));
            if let Some(s) = SHARED.get() {
                s.dragging.store(true, Ordering::Relaxed);
            }
        }
        fn end_drag(&mut self) {
            if let Some((src, _, _)) = self.source.take() {
                src.destroy();
            }
            if let Some(s) = SHARED.get() {
                s.dragging.store(false, Ordering::Relaxed);
            }
            wake();
        }
    }

    fn run(display: usize, surface: usize, rx: Receiver<Vec<PathBuf>>) -> Result<(), Box<dyn std::error::Error>> {
        // SAFETY: the pointers belong to the live winit window; the connection is only borrowed.
        let backend = unsafe { Backend::from_foreign_display(display as *mut _) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<St>(&conn)?;
        let qh = queue.handle();
        let seat: WlSeat = globals.bind(&qh, 1..=5, ())?;
        let manager: WlDataDeviceManager = globals.bind(&qh, 1..=3, ())?;
        let device = manager.get_data_device(&seat, &qh, ());
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface as *mut _)? };
        let origin = WlSurface::from_id(&conn, id)?;
        let mut st = St { manager, device: Some(device), pointer: None, serial: 0, origin, mimes: Default::default(), offer: None, source: None };
        loop {
            while let Ok(p) = rx.try_recv() {
                st.begin_drag(p, &qh);
            }
            if let Some((_, _, t)) = &st.source {
                if t.elapsed() > Duration::from_secs(120) {
                    st.end_drag();
                }
            }
            queue.dispatch_pending(&mut st)?;
            conn.flush()?;
            if let Some(guard) = queue.prepare_read() {
                let fd = guard.connection_fd();
                let mut pfd = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&fd), events: libc::POLLIN, revents: 0 };
                // SAFETY: plain poll(2) on a valid descriptor
                let n = unsafe { libc::poll(&mut pfd, 1, 15) };
                if n > 0 {
                    let _ = guard.read();
                } else {
                    drop(guard);
                }
            }
            queue.dispatch_pending(&mut st)?;
        }
    }

    impl Dispatch<WlRegistry, GlobalListContents> for St {
        fn event(_: &mut Self, _: &WlRegistry, _: wayland_client::protocol::wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlDataDeviceManager, ()> for St {
        fn event(_: &mut Self, _: &WlDataDeviceManager, _: <WlDataDeviceManager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlSeat, ()> for St {
        fn event(st: &mut Self, seat: &WlSeat, ev: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
            if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = ev {
                if c.contains(wl_seat::Capability::Pointer) && st.pointer.is_none() {
                    st.pointer = Some(seat.get_pointer(qh, ()));
                }
            }
        }
    }
    impl Dispatch<WlPointer, ()> for St {
        fn event(st: &mut Self, _: &WlPointer, ev: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            // the serial of the latest button press is what `start_drag` needs
            if let wl_pointer::Event::Button { serial, state: WEnum::Value(wl_pointer::ButtonState::Pressed), .. } = ev {
                st.serial = serial;
            }
        }
    }
    impl Dispatch<WlDataDevice, ()> for St {
        fn event(st: &mut Self, _: &WlDataDevice, ev: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            match ev {
                wl_data_device::Event::DataOffer { id } => {
                    st.mimes.insert(id.id(), vec![]);
                }
                wl_data_device::Event::Motion { x, y, .. } => {
                    set_pos(x, y);
                    wake();
                }
                wl_data_device::Event::Enter { serial, id: Some(offer), x, y, .. } => {
                    set_pos(x, y);
                    let ok = st.mimes.get(&offer.id()).map(|m| m.iter().any(|x| x == MIME)).unwrap_or(false);
                    if ok {
                        offer.accept(serial, Some(MIME.to_string()));
                        if offer.version() >= 3 {
                            offer.set_actions(DndAction::Copy, DndAction::Copy);
                        }
                        if let Some(s) = SHARED.get() {
                            s.hover.store(true, Ordering::Relaxed);
                        }
                        wake();
                    }
                    st.offer = Some(offer);
                }
                wl_data_device::Event::Leave => {
                    if let Some(o) = st.offer.take() {
                        st.mimes.remove(&o.id());
                        o.destroy();
                    }
                    if let Some(s) = SHARED.get() {
                        s.hover.store(false, Ordering::Relaxed);
                    }
                    wake();
                }
                wl_data_device::Event::Drop => {
                    if let Some(s) = SHARED.get() {
                        s.hover.store(false, Ordering::Relaxed);
                    }
                    if let Some(o) = st.offer.take() {
                        st.mimes.remove(&o.id());
                        receive(o);
                    }
                    wake();
                }
                wl_data_device::Event::Selection { id: Some(o) } => {
                    // clipboard offers are not needed
                    st.mimes.remove(&o.id());
                    o.destroy();
                }
                _ => {}
            }
        }
        event_created_child!(St, WlDataDevice, [
            wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
        ]);
    }

    /// Read the dropped `text/uri-list` on a worker thread and queue the paths for the GUI.
    fn receive(offer: WlDataOffer) {
        let mut fds = [0i32; 2];
        // SAFETY: pipe2 fills two new descriptors
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return;
        }
        // SAFETY: both descriptors are fresh and owned here
        let (rd, wr) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        offer.receive(MIME.to_string(), wr.as_fd());
        drop(wr); // the source holds the other end now
        std::thread::spawn(move || {
            let mut text = String::new();
            let mut f = std::fs::File::from(rd);
            let _ = f.read_to_string(&mut text);
            let paths = parse_uri_list(&text);
            if offer.version() >= 3 {
                offer.finish();
            }
            offer.destroy();
            if let Some(s) = SHARED.get() {
                if !paths.is_empty() {
                    s.drops.lock().unwrap().push(paths);
                }
            }
            wake();
        });
    }

    impl Dispatch<WlDataOffer, ()> for St {
        fn event(st: &mut Self, offer: &WlDataOffer, ev: wl_data_offer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let wl_data_offer::Event::Offer { mime_type } = ev {
                st.mimes.entry(offer.id()).or_default().push(mime_type);
            }
        }
    }
    impl Dispatch<WlDataSource, ()> for St {
        fn event(st: &mut Self, _: &WlDataSource, ev: wl_data_source::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            match ev {
                wl_data_source::Event::Send { mime_type, fd } => {
                    if mime_type == MIME {
                        if let Some((_, body, _)) = &st.source {
                            let _ = std::fs::File::from(fd).write_all(body);
                        }
                    }
                }
                wl_data_source::Event::Cancelled | wl_data_source::Event::DndFinished => st.end_drag(),
                _ => {}
            }
        }
    }
}
