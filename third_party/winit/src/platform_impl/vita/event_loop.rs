use std::cell::Cell;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::error::EventLoopError;
use crate::event::{self, StartCause};
use crate::event_loop::{self, ControlFlow, DeviceEvents};
use crate::window::{CustomCursor as RootCustomCursor, CustomCursorSource, Theme, WindowId as RootWindowId};

use super::{MonitorHandle, PlatformSpecificEventLoopAttributes, WindowId, SCREEN_HEIGHT, SCREEN_WIDTH};

/// Wakes the event loop from a wait: set by redraw requests, proxies and window changes.
#[derive(Default)]
pub(crate) struct Waker {
    woken: Mutex<bool>,
    signal: Condvar,
}

impl Waker {
    pub(crate) fn wake(&self) {
        let mut woken = self.woken.lock().unwrap_or_else(|e| e.into_inner());
        *woken = true;
        self.signal.notify_one();
    }

    /// Waits until woken, or until `deadline` when given; true when woken.
    fn wait(&self, deadline: Option<Instant>) -> bool {
        let mut woken = self.woken.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if *woken {
                *woken = false;
                return true;
            }
            match deadline {
                None => woken = self.signal.wait(woken).unwrap_or_else(|e| e.into_inner()),
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return false;
                    }
                    woken = self
                        .signal
                        .wait_timeout(woken, deadline - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                },
            }
        }
    }
}

pub struct EventLoop<T> {
    window_target: event_loop::ActiveEventLoop,
    /// The pad and the touchscreen (`input`), polled every pass of the loop.
    input: std::cell::RefCell<super::input::Input>,
    /// The window input goes to: the last one created (the Vita shows one at a time).
    focused: Cell<Option<WindowId>>,
    user_events_sender: mpsc::Sender<T>,
    user_events_receiver: mpsc::Receiver<T>,
}

impl<T: 'static> EventLoop<T> {
    pub(crate) fn new(_: &PlatformSpecificEventLoopAttributes) -> Result<Self, EventLoopError> {
        let (user_events_sender, user_events_receiver) = mpsc::channel();
        Ok(Self {
            window_target: event_loop::ActiveEventLoop {
                p: ActiveEventLoop {
                    control_flow: Cell::new(ControlFlow::default()),
                    exit: Cell::new(false),
                    next_window: Cell::new(0),
                    creates: Arc::new(Mutex::new(VecDeque::new())),
                    redraws: Arc::new(Mutex::new(VecDeque::new())),
                    destroys: Arc::new(Mutex::new(VecDeque::new())),
                    waker: Arc::new(Waker::default()),
                },
                _marker: PhantomData,
            },
            input: Default::default(),
            focused: Cell::new(None),
            user_events_sender,
            user_events_receiver,
        })
    }

    pub fn run<F>(self, mut event_handler: F) -> Result<(), EventLoopError>
    where
        F: FnMut(event::Event<T>, &event_loop::ActiveEventLoop),
    {
        let target = &self.window_target;
        let mut start_cause = StartCause::Init;

        loop {
            event_handler(event::Event::NewEvents(start_cause), target);
            if start_cause == StartCause::Init {
                event_handler(event::Event::Resumed, target);
            }

            // A new window fills the screen: tell the game its size and place once.
            while let Some(window_id) = pop(&target.p.creates) {
                self.focused.set(Some(window_id));
                let window_id = RootWindowId(window_id);
                event_handler(
                    event::Event::WindowEvent {
                        window_id,
                        event: event::WindowEvent::Resized((SCREEN_WIDTH, SCREEN_HEIGHT).into()),
                    },
                    target,
                );
                event_handler(
                    event::Event::WindowEvent {
                        window_id,
                        event: event::WindowEvent::Moved((0, 0).into()),
                    },
                    target,
                );
                event_handler(
                    event::Event::WindowEvent { window_id, event: event::WindowEvent::Focused(true) },
                    target,
                );
            }

            while let Some(window_id) = pop(&target.p.destroys) {
                event_handler(
                    event::Event::WindowEvent {
                        window_id: RootWindowId(window_id),
                        event: event::WindowEvent::Destroyed,
                    },
                    target,
                );
            }

            if let Some(window_id) = self.focused.get() {
                let events = self.input.borrow_mut().poll();
                for event in events {
                    event_handler(
                        event::Event::WindowEvent { window_id: RootWindowId(window_id), event },
                        target,
                    );
                }
            }

            while let Ok(event) = self.user_events_receiver.try_recv() {
                event_handler(event::Event::UserEvent(event), target);
            }

            // The redraws lock is not held while the game draws.
            while let Some(window_id) = pop(&target.p.redraws) {
                event_handler(
                    event::Event::WindowEvent {
                        window_id: RootWindowId(window_id),
                        event: event::WindowEvent::RedrawRequested,
                    },
                    target,
                );
            }

            event_handler(event::Event::AboutToWait, target);

            if target.p.exiting() {
                break;
            }

            let requested_resume = match target.p.control_flow() {
                ControlFlow::Poll => {
                    start_cause = StartCause::Poll;
                    continue;
                },
                ControlFlow::Wait => None,
                ControlFlow::WaitUntil(instant) => Some(instant),
            };
            // Nothing wakes the loop for the pad or the touchscreen: poll them at least every 16 ms.
            let input_poll = self.focused.get().map(|_| Instant::now() + Duration::from_millis(16));
            let requested_resume = match (requested_resume, input_poll) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let start = Instant::now();
            let woken = target.p.waker.wait(requested_resume);
            start_cause = match requested_resume {
                Some(requested_resume) if !woken => {
                    StartCause::ResumeTimeReached { start, requested_resume }
                },
                _ => StartCause::WaitCancelled { start, requested_resume },
            };
        }

        event_handler(event::Event::LoopExiting, target);
        Ok(())
    }

    pub fn window_target(&self) -> &event_loop::ActiveEventLoop {
        &self.window_target
    }

    pub fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy {
            user_events_sender: self.user_events_sender.clone(),
            waker: self.window_target.p.waker.clone(),
        }
    }
}

fn pop(queue: &Mutex<VecDeque<WindowId>>) -> Option<WindowId> {
    queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front()
}

pub struct EventLoopProxy<T: 'static> {
    user_events_sender: mpsc::Sender<T>,
    waker: Arc<Waker>,
}

impl<T> EventLoopProxy<T> {
    pub fn send_event(&self, event: T) -> Result<(), event_loop::EventLoopClosed<T>> {
        self.user_events_sender
            .send(event)
            .map_err(|mpsc::SendError(x)| event_loop::EventLoopClosed(x))?;
        self.waker.wake();
        Ok(())
    }
}

impl<T> Clone for EventLoopProxy<T> {
    fn clone(&self) -> Self {
        Self { user_events_sender: self.user_events_sender.clone(), waker: self.waker.clone() }
    }
}

impl<T> Unpin for EventLoopProxy<T> {}

pub struct ActiveEventLoop {
    control_flow: Cell<ControlFlow>,
    exit: Cell<bool>,
    next_window: Cell<u64>,
    pub(super) creates: Arc<Mutex<VecDeque<WindowId>>>,
    pub(super) redraws: Arc<Mutex<VecDeque<WindowId>>>,
    pub(super) destroys: Arc<Mutex<VecDeque<WindowId>>>,
    pub(super) waker: Arc<Waker>,
}

impl ActiveEventLoop {
    /// A fresh window id; the screen may be "opened" more than once (the loading screen, then the game).
    pub(super) fn next_window_id(&self) -> WindowId {
        let id = self.next_window.get();
        self.next_window.set(id + 1);
        WindowId::from(id)
    }

    pub fn create_custom_cursor(&self, source: CustomCursorSource) -> RootCustomCursor {
        let _ = source.inner;
        RootCustomCursor { inner: super::PlatformCustomCursor }
    }

    pub fn primary_monitor(&self) -> Option<MonitorHandle> {
        Some(MonitorHandle)
    }

    pub fn available_monitors(&self) -> VecDeque<MonitorHandle> {
        VecDeque::from([MonitorHandle])
    }

    #[inline]
    pub fn listen_device_events(&self, _allowed: DeviceEvents) {}

    #[cfg(feature = "rwh_05")]
    #[inline]
    pub fn raw_display_handle_rwh_05(&self) -> rwh_05::RawDisplayHandle {
        rwh_05::RawDisplayHandle::Orbital(rwh_05::OrbitalDisplayHandle::empty())
    }

    #[inline]
    pub fn system_theme(&self) -> Option<Theme> {
        None
    }

    /// No display handle: the Vita has no window system for a graphics API to attach to.
    #[cfg(feature = "rwh_06")]
    #[inline]
    pub fn raw_display_handle_rwh_06(
        &self,
    ) -> Result<rwh_06::RawDisplayHandle, rwh_06::HandleError> {
        Err(rwh_06::HandleError::NotSupported)
    }

    pub fn set_control_flow(&self, control_flow: ControlFlow) {
        self.control_flow.set(control_flow)
    }

    pub fn control_flow(&self) -> ControlFlow {
        self.control_flow.get()
    }

    pub(crate) fn exit(&self) {
        self.exit.set(true);
    }

    pub(crate) fn exiting(&self) -> bool {
        self.exit.get()
    }

    pub(crate) fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle
    }
}

#[derive(Clone)]
pub(crate) struct OwnedDisplayHandle;

impl OwnedDisplayHandle {
    #[cfg(feature = "rwh_05")]
    #[inline]
    pub fn raw_display_handle_rwh_05(&self) -> rwh_05::RawDisplayHandle {
        rwh_05::OrbitalDisplayHandle::empty().into()
    }

    #[cfg(feature = "rwh_06")]
    #[inline]
    pub fn raw_display_handle_rwh_06(
        &self,
    ) -> Result<rwh_06::RawDisplayHandle, rwh_06::HandleError> {
        Err(rwh_06::HandleError::NotSupported)
    }
}
