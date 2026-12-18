use core::num::NonZeroI16;

use crate::{
    DockView, Environment, Error, IconImage, MAX_QUERY, MAX_SECTIONS, Message, Number, PluginId, Route, Section,
    Settings, Text,
};

pub type Tick = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Revision {
    pub generation: u64,
    pub section: Section,
    pub number: Number,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Disposition {
    Replied(Number),
    TimedOut(Number),
    Canceled(Number),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Request {
    section: Section,
    id: Number,
    until: Tick,
}

const INITIALIZE_ID: Number = Number::MIN;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum HostPhase {
    Starting(Tick),
    Handshake(Request),
    FirstView(Tick),
    Ready { pending: Option<Request> },
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Host {
    generation: u64,
    next: Number,
    phase: HostPhase,
    revisions: [Option<Number>; MAX_SECTIONS],
    /// The newest launcher query, whose results and actions are accepted.
    launcher: Option<Number>,
}

#[allow(clippy::large_enum_variant)] // The embedded wire view stays on the stack.
pub enum HostEvent {
    Initialized,
    View(Revision, Option<DockView>),
    Replied(Disposition),
    Attention(Section, bool),
    RegisterIcon(u16, IconImage),
}

impl Host {
    pub fn starting(generation: u64, until: Tick) -> Self {
        Self {
            generation,
            next: Number::new(2).unwrap(),
            phase: HostPhase::Starting(until),
            revisions: [None; MAX_SECTIONS],
            launcher: None,
        }
    }

    /// Sends a launcher query once initialized. IDs must rise; an older query
    /// gets no message, so its late results are dropped by the host.
    pub fn query(&mut self, id: Number, text: Text<MAX_QUERY>) -> Result<Option<Message>, Error> {
        if !matches!(self.phase, HostPhase::Ready { .. }) || self.launcher.is_some_and(|old| id <= old) {
            return Ok(None);
        }
        self.launcher = Some(id);
        Ok(Some(Message::V01(Route::Query { id, text })))
    }

    pub fn launcher(&self) -> Option<Number> {
        self.launcher
    }

    /// Opens a result of the newest query, as an activation with that query's
    /// ID. The plugin replies with Activated.
    pub fn open_result(&mut self, id: Number, action: u16, now: Tick, until: Tick) -> Result<Option<Message>, Error> {
        if self.launcher != Some(id) || !matches!(self.phase, HostPhase::Ready { pending: None }) {
            return Ok(None);
        }
        if now >= until {
            return Err(Error::Deadline);
        }
        self.phase = HostPhase::Ready {
            pending: Some(Request {
                section: Section::FIRST,
                id,
                until,
            }),
        };
        Ok(Some(Message::V01(Route::OpenResult { id, action })))
    }

    pub fn deadline(&self) -> Option<Tick> {
        match self.phase {
            HostPhase::Starting(until) | HostPhase::FirstView(until) => Some(until),
            HostPhase::Handshake(request)
            | HostPhase::Ready {
                pending: Some(request), ..
            } => Some(request.until),
            HostPhase::Ready { pending: None, .. } | HostPhase::Closed => None,
        }
    }

    pub fn connected(&mut self, now: Tick, plugin: PluginId) -> Result<Message, Error> {
        let HostPhase::Starting(until) = self.phase else {
            return Err(Error::State);
        };
        if now >= until {
            return Err(Error::Deadline);
        }
        self.phase = HostPhase::Handshake(Request {
            section: Section::FIRST,
            id: INITIALIZE_ID,
            until,
        });
        Ok(Message::V01(Route::Initialize {
            id: INITIALIZE_ID,
            plugin,
        }))
    }

    pub fn received(&mut self, generation: u64, now: Tick, message: Message) -> Result<HostEvent, Error> {
        if generation != self.generation {
            return Err(Error::Stale);
        }
        if self.deadline().is_some_and(|until| now >= until) {
            return Err(Error::Deadline);
        }
        let Message::V01(route) = message;
        match (self.phase, route) {
            (HostPhase::Handshake(request), Route::Initialized { id }) if request.id == id => {
                self.phase = HostPhase::FirstView(request.until);
                Ok(HostEvent::Initialized)
            }
            (
                HostPhase::FirstView(_) | HostPhase::Ready { .. },
                Route::DockView {
                    section,
                    revision,
                    view,
                },
            ) => {
                let current = &mut self.revisions[section.index()];
                if current.is_some_and(|current| revision <= current) {
                    return Err(Error::State);
                }
                *current = Some(revision);
                if matches!(self.phase, HostPhase::FirstView(_)) {
                    self.phase = HostPhase::Ready { pending: None };
                }
                Ok(HostEvent::View(
                    Revision {
                        generation,
                        section,
                        number: revision,
                    },
                    view,
                ))
            }
            (HostPhase::Ready { pending: Some(request) }, Route::Activated { section, id, .. })
                if request.id == id && request.section == section =>
            {
                self.phase = HostPhase::Ready { pending: None };
                Ok(HostEvent::Replied(Disposition::Replied(id)))
            }
            (HostPhase::Ready { .. }, Route::Attention { section, active })
                if self.revisions[section.index()].is_some() =>
            {
                Ok(HostEvent::Attention(section, active))
            }
            (HostPhase::FirstView(_) | HostPhase::Ready { .. }, Route::RegisterIcon { id, image }) => {
                Ok(HostEvent::RegisterIcon(id, image))
            }
            _ => Err(Error::State),
        }
    }

    pub fn activate(
        &mut self,
        observed: Revision,
        action: u16,
        now: Tick,
        until: Tick,
    ) -> Result<Option<Message>, Error> {
        Ok(self.request(observed, now, until)?.map(|(id, revision)| {
            Message::V01(Route::Activate {
                section: observed.section,
                id,
                revision,
                action,
            })
        }))
    }

    pub fn scroll(
        &mut self,
        observed: Revision,
        action: u16,
        notches: NonZeroI16,
        now: Tick,
        until: Tick,
    ) -> Result<Option<Message>, Error> {
        Ok(self.request(observed, now, until)?.map(|(id, revision)| {
            Message::V01(Route::Scroll {
                section: observed.section,
                id,
                revision,
                action,
                notches,
            })
        }))
    }

    fn request(&mut self, observed: Revision, now: Tick, until: Tick) -> Result<Option<(Number, Number)>, Error> {
        if !matches!(self.phase, HostPhase::Ready { pending: None })
            || observed.generation != self.generation
            || self.revisions[observed.section.index()] != Some(observed.number)
        {
            return Ok(None);
        }
        if now >= until {
            return Err(Error::Deadline);
        }
        let id = self.next;
        self.next = id.checked_add(1).ok_or(Error::Number)?;
        self.phase = HostPhase::Ready {
            pending: Some(Request {
                section: observed.section,
                id,
                until,
            }),
        };
        Ok(Some((id, observed.number)))
    }

    /// Close is idempotent. A pending request leaves the machine exactly once.
    pub fn close(&mut self, now: Tick) -> Option<Disposition> {
        let pending = match self.phase {
            HostPhase::Handshake(request) => Some(request),
            HostPhase::Ready { pending, .. } => pending,
            _ => None,
        };
        self.phase = HostPhase::Closed;
        pending.map(|request| {
            if now >= request.until {
                Disposition::TimedOut(request.id)
            } else {
                Disposition::Canceled(request.id)
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PluginPhase {
    Handshake(Tick),
    Initializing(Request),
    Ready { last: Number, pending: Option<Request> },
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Plugin {
    phase: PluginPhase,
    revisions: [Option<Number>; MAX_SECTIONS],
    /// The newest launcher query, kept apart from dock request IDs.
    launcher_last: Option<Number>,
}

#[allow(clippy::large_enum_variant)] // Keeps the protocol usable without an allocator.
pub enum PluginEvent {
    Initialize(Number),
    Settings(Settings),
    Environment(Environment),
    Activate {
        section: Section,
        id: Number,
        action: u16,
        current: bool,
    },
    Scroll {
        section: Section,
        id: Number,
        action: u16,
        notches: NonZeroI16,
        current: bool,
    },
    // Launcher events.
    Query {
        id: Number,
        text: Text<MAX_QUERY>,
    },
    OpenResult {
        id: Number,
        action: u16,
    },
}

impl Plugin {
    pub fn connected(until: Tick) -> Self {
        Self {
            phase: PluginPhase::Handshake(until),
            revisions: [None; MAX_SECTIONS],
            launcher_last: None,
        }
    }

    pub fn received(&mut self, now: Tick, until: Tick, expected: &str, message: Message) -> Result<PluginEvent, Error> {
        let Message::V01(route) = message;
        let (route, notches) = match route {
            Route::Scroll {
                section,
                id,
                revision,
                action,
                notches,
            } => (
                Route::Activate {
                    section,
                    id,
                    revision,
                    action,
                },
                Some(notches),
            ),
            route => (route, None),
        };
        match (self.phase, route) {
            (PluginPhase::Ready { .. }, Route::Environment(environment)) => Ok(PluginEvent::Environment(environment)),
            (PluginPhase::Ready { .. }, Route::Settings(settings)) => Ok(PluginEvent::Settings(settings)),
            (PluginPhase::Handshake(deadline), Route::Initialize { id, plugin }) => {
                if now >= deadline {
                    return Err(Error::Deadline);
                }
                if id != INITIALIZE_ID || plugin.as_str() != expected {
                    return Err(Error::State);
                }
                self.phase = PluginPhase::Initializing(Request {
                    section: Section::FIRST,
                    id,
                    until: deadline,
                });
                Ok(PluginEvent::Initialize(id))
            }
            // Launcher queries have their own rising ID space, so they never
            // collide with the dock's activate and scroll IDs.
            (PluginPhase::Ready { .. }, Route::Query { id, text })
                if self.launcher_last.is_none_or(|last| id > last) =>
            {
                self.launcher_last = Some(id);
                Ok(PluginEvent::Query { id, text })
            }
            (PluginPhase::Ready { last, pending: None }, Route::OpenResult { id, action })
                if self.launcher_last == Some(id) =>
            {
                if now >= until {
                    return Err(Error::Deadline);
                }
                self.phase = PluginPhase::Ready {
                    last,
                    pending: Some(Request {
                        section: Section::FIRST,
                        id,
                        until,
                    }),
                };
                Ok(PluginEvent::OpenResult { id, action })
            }
            (
                PluginPhase::Ready { last, pending: None },
                Route::Activate {
                    section,
                    id,
                    revision: target,
                    action,
                },
            ) if id > last && self.revisions[section.index()].is_some() => {
                if now >= until {
                    return Err(Error::Deadline);
                }
                self.phase = PluginPhase::Ready {
                    last: id,
                    pending: Some(Request { section, id, until }),
                };
                let current = self.revisions[section.index()] == Some(target);
                match notches {
                    Some(notches) => Ok(PluginEvent::Scroll {
                        section,
                        id,
                        action,
                        notches,
                        current,
                    }),
                    None => Ok(PluginEvent::Activate {
                        section,
                        id,
                        action,
                        current,
                    }),
                }
            }
            _ => Err(Error::State),
        }
    }

    pub fn reply(&mut self, now: Tick, id: Number, accepted: bool) -> Result<Message, Error> {
        let (request, next, message) = match self.phase {
            PluginPhase::Initializing(request) => (
                request,
                PluginPhase::Ready {
                    last: id,
                    pending: None,
                },
                Route::Initialized { id },
            ),
            PluginPhase::Ready {
                last,
                pending: Some(request),
            } => (
                request,
                PluginPhase::Ready { last, pending: None },
                Route::Activated {
                    section: request.section,
                    id,
                    accepted,
                },
            ),
            _ => return Err(Error::State),
        };
        if now >= request.until {
            return Err(Error::Deadline);
        }
        if request.id != id {
            return Err(Error::State);
        }
        self.phase = next;
        Ok(Message::V01(message))
    }

    pub fn view(&mut self, view: Option<DockView>) -> Result<Message, Error> {
        self.section_view(Section::FIRST, view)
    }

    pub fn section_view(&mut self, section: Section, view: Option<DockView>) -> Result<Message, Error> {
        if !matches!(self.phase, PluginPhase::Ready { .. }) {
            return Err(Error::State);
        }
        let current = &mut self.revisions[section.index()];
        let revision = match *current {
            Some(previous) => previous.checked_add(1).ok_or(Error::Number)?,
            None => Number::MIN,
        };
        *current = Some(revision);
        Ok(Message::V01(Route::DockView {
            section,
            revision,
            view,
        }))
    }

    pub fn attention(&self, active: bool) -> Result<Message, Error> {
        self.section_attention(Section::FIRST, active)
    }

    pub fn section_attention(&self, section: Section, active: bool) -> Result<Message, Error> {
        if !matches!(self.phase, PluginPhase::Ready { .. }) || self.revisions[section.index()].is_none() {
            return Err(Error::State);
        }
        Ok(Message::V01(Route::Attention { section, active }))
    }

    pub fn register_icon(&self, id: u16, image: IconImage) -> Result<Message, Error> {
        if !matches!(self.phase, PluginPhase::Ready { .. }) {
            return Err(Error::State);
        }
        Ok(Message::V01(Route::RegisterIcon { id, image }))
    }

    pub fn close(&mut self, now: Tick) -> Option<Disposition> {
        let pending = match self.phase {
            PluginPhase::Initializing(request) => Some(request),
            PluginPhase::Ready { pending, .. } => pending,
            _ => None,
        };
        self.phase = PluginPhase::Closed;
        pending.map(|request| {
            if now >= request.until {
                Disposition::TimedOut(request.id)
            } else {
                Disposition::Canceled(request.id)
            }
        })
    }
}
