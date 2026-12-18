use core::num::NonZeroI16;

use crate::{DockView, Error, Message, Number, PluginId, Route, Route02, Settings, Version};

pub type Tick = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Revision {
    pub generation: u64,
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
    id: Number,
    until: Tick,
}

const INITIALIZE_ID: Number = Number::MIN;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum HostPhase {
    Starting(Tick),
    Handshake(Request),
    FirstView(Tick),
    Ready { revision: Number, pending: Option<Request> },
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Host {
    version: Version,
    generation: u64,
    next: Number,
    phase: HostPhase,
}

#[allow(clippy::large_enum_variant)] // The embedded wire view stays on the stack.
pub enum HostEvent {
    Initialized,
    View(Revision, Option<DockView>),
    Replied(Disposition),
    Attention(bool),
}

impl Host {
    pub fn starting(generation: u64, until: Tick) -> Self {
        Self::starting_with(Version::V01, generation, until)
    }

    pub fn starting_with(version: Version, generation: u64, until: Tick) -> Self {
        Self {
            version,
            generation,
            next: Number::new(2).unwrap(),
            phase: HostPhase::Starting(until),
        }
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
            id: INITIALIZE_ID,
            until,
        });
        Ok(self.version.message(Route::Initialize {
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
        let route = match (self.version, message) {
            (Version::V01, Message::V01(route)) | (Version::V02, Message::V02(Route02::Common(route))) => route,
            (Version::V02, Message::V02(Route02::Attention { active })) => {
                return if matches!(self.phase, HostPhase::Ready { .. }) {
                    Ok(HostEvent::Attention(active))
                } else {
                    Err(Error::State)
                };
            }
            (Version::V02, Message::V02(Route02::Scroll { .. })) => return Err(Error::State),
            _ => return Err(Error::Version),
        };
        match (self.phase, route) {
            (HostPhase::Handshake(request), Route::Initialized { id }) if request.id == id => {
                self.phase = HostPhase::FirstView(request.until);
                Ok(HostEvent::Initialized)
            }
            (HostPhase::FirstView(_), Route::DockView { revision, view }) => {
                self.phase = HostPhase::Ready {
                    revision,
                    pending: None,
                };
                Ok(HostEvent::View(
                    Revision {
                        generation,
                        number: revision,
                    },
                    view,
                ))
            }
            (
                HostPhase::Ready {
                    revision: current,
                    pending,
                },
                Route::DockView { revision, view },
            ) if revision > current => {
                self.phase = HostPhase::Ready { revision, pending };
                Ok(HostEvent::View(
                    Revision {
                        generation,
                        number: revision,
                    },
                    view,
                ))
            }
            (
                HostPhase::Ready {
                    revision,
                    pending: Some(request),
                },
                Route::Activated { id, .. },
            ) if request.id == id => {
                self.phase = HostPhase::Ready {
                    revision,
                    pending: None,
                };
                Ok(HostEvent::Replied(Disposition::Replied(id)))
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
        let version = self.version;
        self.request(observed, now, until, |id, revision| {
            version.message(Route::Activate { id, revision, action })
        })
    }

    pub fn scroll(
        &mut self,
        observed: Revision,
        action: u16,
        notches: NonZeroI16,
        now: Tick,
        until: Tick,
    ) -> Result<Option<Message>, Error> {
        if self.version != Version::V02 {
            return Err(Error::Version);
        }
        self.request(observed, now, until, |id, revision| {
            Message::V02(Route02::Scroll {
                id,
                revision,
                action,
                notches,
            })
        })
    }

    fn request(
        &mut self,
        observed: Revision,
        now: Tick,
        until: Tick,
        message: impl FnOnce(Number, Number) -> Message,
    ) -> Result<Option<Message>, Error> {
        let HostPhase::Ready {
            revision,
            pending: None,
        } = self.phase
        else {
            return Ok(None);
        };
        if observed
            != (Revision {
                generation: self.generation,
                number: revision,
            })
        {
            return Ok(None);
        }
        if now >= until {
            return Err(Error::Deadline);
        }
        let id = self.next;
        self.next = id.checked_add(1).ok_or(Error::Number)?;
        self.phase = HostPhase::Ready {
            revision,
            pending: Some(Request { id, until }),
        };
        Ok(Some(message(id, revision)))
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
    Ready {
        last: Number,
        revision: Option<Number>,
        pending: Option<Request>,
    },
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Plugin {
    version: Version,
    phase: PluginPhase,
}

#[allow(clippy::large_enum_variant)] // Keeps the protocol usable without an allocator.
pub enum PluginEvent {
    Initialize(Number),
    Settings(Settings),
    Activate {
        id: Number,
        action: u16,
        current: bool,
    },
    Scroll {
        id: Number,
        action: u16,
        notches: NonZeroI16,
        current: bool,
    },
}

impl Plugin {
    pub fn connected(until: Tick) -> Self {
        Self::connected_with(Version::V01, until)
    }

    pub fn connected_with(version: Version, until: Tick) -> Self {
        Self {
            version,
            phase: PluginPhase::Handshake(until),
        }
    }

    pub fn received(&mut self, now: Tick, until: Tick, expected: &str, message: Message) -> Result<PluginEvent, Error> {
        let (route, notches) = match (self.version, message) {
            (Version::V01, Message::V01(route)) | (Version::V02, Message::V02(Route02::Common(route))) => (route, None),
            (
                Version::V02,
                Message::V02(Route02::Scroll {
                    id,
                    revision,
                    action,
                    notches,
                }),
            ) => (Route::Activate { id, revision, action }, Some(notches)),
            (Version::V02, Message::V02(Route02::Attention { .. })) => return Err(Error::State),
            _ => return Err(Error::Version),
        };
        match (self.phase, route) {
            (PluginPhase::Ready { .. }, Route::Settings(settings)) => Ok(PluginEvent::Settings(settings)),
            (PluginPhase::Handshake(deadline), Route::Initialize { id, plugin }) => {
                if now >= deadline {
                    return Err(Error::Deadline);
                }
                if id != INITIALIZE_ID || plugin.as_str() != expected {
                    return Err(Error::State);
                }
                self.phase = PluginPhase::Initializing(Request { id, until: deadline });
                Ok(PluginEvent::Initialize(id))
            }
            (
                PluginPhase::Ready {
                    last,
                    revision: Some(revision),
                    pending: None,
                },
                Route::Activate {
                    id,
                    revision: target,
                    action,
                },
            ) if id > last => {
                if now >= until {
                    return Err(Error::Deadline);
                }
                self.phase = PluginPhase::Ready {
                    last: id,
                    revision: Some(revision),
                    pending: Some(Request { id, until }),
                };
                let current = target == revision;
                match notches {
                    Some(notches) => Ok(PluginEvent::Scroll {
                        id,
                        action,
                        notches,
                        current,
                    }),
                    None => Ok(PluginEvent::Activate { id, action, current }),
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
                    revision: None,
                    pending: None,
                },
                Route::Initialized { id },
            ),
            PluginPhase::Ready {
                last,
                revision,
                pending: Some(request),
            } => (
                request,
                PluginPhase::Ready {
                    last,
                    revision,
                    pending: None,
                },
                Route::Activated { id, accepted },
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
        Ok(self.version.message(message))
    }

    pub fn view(&mut self, view: Option<DockView>) -> Result<Message, Error> {
        let PluginPhase::Ready {
            last,
            revision,
            pending,
        } = self.phase
        else {
            return Err(Error::State);
        };
        let revision = match revision {
            Some(previous) => previous.checked_add(1).ok_or(Error::Number)?,
            None => Number::MIN,
        };
        self.phase = PluginPhase::Ready {
            last,
            revision: Some(revision),
            pending,
        };
        Ok(self.version.message(Route::DockView { revision, view }))
    }

    pub fn attention(&self, active: bool) -> Result<Message, Error> {
        if self.version != Version::V02 {
            return Err(Error::Version);
        }
        if !matches!(self.phase, PluginPhase::Ready { revision: Some(_), .. }) {
            return Err(Error::State);
        }
        Ok(Message::V02(Route02::Attention { active }))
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
