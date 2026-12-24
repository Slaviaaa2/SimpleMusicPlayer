//! File drops and window activation on Wayland. winit implements neither, so
//! this opens a second event queue on the window's own `wl_display` and talks
//! to `wl_data_device` and `xdg_activation_v1` directly.

use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Mutex;
use std::thread::JoinHandle;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::pipe::{PipeFlags, pipe_with};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

const URI_LIST_MIME: &str = "text/uri-list";
/// How long a drag source may stall before its transfer is abandoned.
const TRANSFER_TIMEOUT: Timespec = Timespec { tv_sec: 2, tv_nsec: 0 };

/// Must be dropped before the window's Wayland connection is closed; dropping
/// it stops the worker thread that reads from that connection.
pub struct WaylandIntegration(Option<Session>);

struct Session {
    connection: Connection,
    surface: WlSurface,
    activation: Option<XdgActivationV1>,
    worker: Option<JoinHandle<()>>,
    /// Closing this end wakes the worker and makes it exit.
    stop_signal: Option<OwnedFd>,
}

impl WaylandIntegration {
    /// Fails while winit has not created its native window yet; retry then.
    /// On X11 this succeeds without doing anything.
    pub fn attach(window: &slint::Window, on_drop: impl Fn(Vec<String>) + Send + 'static) -> Result<Self, String> {
        let handle = window.window_handle();
        let display = handle.display_handle().map_err(|err| err.to_string())?.as_raw();
        let surface = handle.window_handle().map_err(|err| err.to_string())?.as_raw();
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(surface)) = (display, surface) else {
            return Ok(Self(None));
        };

        // SAFETY: both pointers come from the live window, and `main` drops
        // this integration before Slint tears the connection down.
        let session = unsafe { Session::start(display.display.as_ptr(), surface.surface.as_ptr(), on_drop) };
        session
            .map(|session| Self(Some(session)))
            .map_err(|err| err.to_string())
    }

    /// Wayland only lets a window take focus with a token that the launching
    /// application obtained from the compositor.
    pub fn activate(&self, window: &slint::Window, token: Option<&str>) {
        let Some(session) = &self.0 else {
            window.set_minimized(false);
            return;
        };
        if let Some(activation) = &session.activation
            && let Some(token) = token
        {
            activation.activate(token.to_string(), &session.surface);
            let _ = session.connection.flush();
        }
    }
}

impl Session {
    /// # Safety
    /// `display` and `surface` must be valid `wl_display` / `wl_surface`
    /// pointers that outlive the returned session.
    unsafe fn start(
        display: *mut c_void,
        surface: *mut c_void,
        on_drop: impl Fn(Vec<String>) + Send + 'static,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let connection = Connection::from_backend(backend);
        let surface_id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast())? };
        let surface = WlSurface::from_id(&connection, surface_id)?;

        let (globals, queue) = registry_queue_init::<DropState>(&connection)?;
        let activation = globals.bind(&queue.handle(), 1..=1, ()).ok();
        let (stop_receiver, stop_signal) = pipe_with(PipeFlags::CLOEXEC)?;

        let worker_connection = connection.clone();
        let worker = std::thread::Builder::new().name("wayland-drop".into()).spawn(move || {
            let mut state = DropState {
                connection: worker_connection,
                current: None,
                on_drop: Box::new(on_drop),
            };
            if let Err(err) = run_worker(&globals, queue, &mut state, &stop_receiver) {
                eprintln!("Drag and drop stopped working: {err}");
            }
        })?;

        Ok(Self {
            connection,
            surface,
            activation,
            worker: Some(worker),
            stop_signal: Some(stop_signal),
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.stop_signal.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run_worker(
    globals: &GlobalList,
    mut queue: EventQueue<DropState>,
    state: &mut DropState,
    stop: &OwnedFd,
) -> Result<(), Box<dyn std::error::Error>> {
    let handle = queue.handle();
    let manager: WlDataDeviceManager = globals.bind(&handle, 3..=3, ())?;
    let seat: WlSeat = globals.bind(&handle, 1..=1, ())?;
    let device = manager.get_data_device(&seat, &handle, ());

    loop {
        queue.dispatch_pending(state)?;
        queue.flush()?;
        let Some(guard) = queue.prepare_read() else {
            continue;
        };

        let connection_fd = guard.connection_fd();
        let mut fds = [
            PollFd::new(&connection_fd, PollFlags::IN),
            PollFd::new(stop, PollFlags::IN),
        ];
        match poll(&mut fds, None) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => return Err(err.into()),
        }
        let [connection_ready, stop_requested] = fds.map(|fd| !fd.revents().is_empty());

        if stop_requested {
            break;
        }
        if connection_ready {
            match guard.read() {
                Err(wayland_client::backend::WaylandError::Io(err)) if err.kind() == io::ErrorKind::WouldBlock => {}
                result => {
                    result?;
                }
            }
        }
    }

    device.release();
    let _ = queue.flush();
    Ok(())
}

struct DropState {
    connection: Connection,
    /// The offer hovering over the window, if it carries files.
    current: Option<WlDataOffer>,
    on_drop: Box<dyn Fn(Vec<String>) + Send>,
}

impl DropState {
    fn receive(&self, offer: &WlDataOffer) -> io::Result<Vec<String>> {
        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC)?;
        offer.receive(URI_LIST_MIME.to_string(), writer.as_fd());
        self.connection.flush().map_err(io::Error::other)?;
        // Our copy has to be closed, or the pipe never reports end of file.
        drop(writer);

        let payload = read_with_timeout(reader)?;
        Ok(smp_core::parse_uri_list(&String::from_utf8_lossy(&payload)))
    }
}

fn read_with_timeout(reader: OwnedFd) -> io::Result<Vec<u8>> {
    let mut reader = File::from(reader);
    let mut payload = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        if poll(&mut [PollFd::new(&reader, PollFlags::IN)], Some(&TRANSFER_TIMEOUT))? == 0 {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match reader.read(&mut buffer)? {
            0 => return Ok(payload),
            count => payload.extend_from_slice(&buffer[..count]),
        }
    }
}

/// MIME types announced for an offer, collected before it is used.
#[derive(Default)]
struct OfferedTypes(Mutex<Vec<String>>);

impl Dispatch<WlDataDevice, ()> for DropState {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter {
                serial,
                id: Some(offer),
                ..
            } => {
                let has_files = offer
                    .data::<OfferedTypes>()
                    .is_some_and(|types| types.0.lock().unwrap().iter().any(|mime| mime == URI_LIST_MIME));
                if has_files {
                    offer.accept(serial, Some(URI_LIST_MIME.to_string()));
                    offer.set_actions(DndAction::Copy, DndAction::Copy);
                    state.current = Some(offer);
                } else {
                    offer.accept(serial, None);
                    offer.destroy();
                }
            }
            wl_data_device::Event::Leave => {
                if let Some(offer) = state.current.take() {
                    offer.destroy();
                }
            }
            wl_data_device::Event::Drop => {
                if let Some(offer) = state.current.take() {
                    match state.receive(&offer) {
                        Ok(sources) => {
                            offer.finish();
                            if !sources.is_empty() {
                                (state.on_drop)(sources);
                            }
                        }
                        Err(err) => eprintln!("Could not read the dropped files: {err}"),
                    }
                    offer.destroy();
                }
            }
            // Clipboard contents are Slint's business.
            wl_data_device::Event::Selection { id: Some(offer) } => offer.destroy(),
            _ => {}
        }
    }

    event_created_child!(DropState, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, OfferedTypes::default()),
    ]);
}

impl Dispatch<WlDataOffer, OfferedTypes> for DropState {
    fn event(
        _: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        types: &OfferedTypes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            types.0.lock().unwrap().push(mime_type);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for DropState {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(DropState: ignore WlSeat);
delegate_noop!(DropState: WlDataDeviceManager);
delegate_noop!(DropState: XdgActivationV1);
