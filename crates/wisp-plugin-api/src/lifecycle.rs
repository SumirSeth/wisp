use core::num::NonZeroI16;

use crate::{
    ClockFace, ClockInput, DockView, Environment, Error, IconImage, MAX_NOTICE, MAX_SECTIONS, MAX_TILES, MAX_TITLE,
    Message, Number, PluginId, QueryText, Route, Section, Settings, Text, Tile, TileIndex,
};

/// A timestamp in milliseconds from the caller's monotonic origin.
pub type Tick = u64;

/// A displayed dock section revision within one connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Revision {
    /// The host's connection generation.
    pub generation: u64,
    /// The dock section's manifest index.
    pub section: Section,
    /// The companion's increasing revision number.
    pub number: Number,
}

// --- Now tiles and notifications ---

/// A displayed Now tile revision within one connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileRevision {
    /// The host's connection generation.
    pub generation: u64,
    /// The tile's manifest index.
    pub tile: TileIndex,
    /// The companion's increasing revision number.
    pub number: Number,
}

/// Which control a pending request was sent for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Target {
    Section(Section),
    Tile(TileIndex),
    Clock,
    Shortcut,
    Notification,
}

// --- end Now tiles and notifications ---

/// The terminal outcome of a pending request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Disposition {
    /// A matching reply arrived before the deadline.
    Replied(Number),
    /// The request reached its deadline without a reply.
    TimedOut(Number),
    /// The connection closed before the deadline.
    Canceled(Number),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Request {
    target: Target,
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

/// The host-side handshake, revision and request state.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Host {
    generation: u64,
    next: Number,
    phase: HostPhase,
    /// Whether the companion is expected to publish a first view before it
    /// can serve launcher queries. A launcher-only companion declares no
    /// visual contribution, so its handshake goes straight to Ready.
    expects_view: bool,
    revisions: [Option<Number>; MAX_SECTIONS],
    tiles: [Option<Number>; MAX_TILES],
    clock: Option<Number>,
    /// The newest launcher query, whose results and actions are accepted.
    launcher: Option<Number>,
}

/// An accepted companion message interpreted by Wisp.
#[allow(clippy::large_enum_variant)] // The embedded wire view stays on the stack.
pub enum HostEvent {
    /// The companion acknowledged the handshake.
    Initialized,
    /// An updated clock face, or None to withdraw the face.
    Clock(Option<ClockFace>),
    /// A new dock section revision with its optional contents.
    View(Revision, Option<DockView>),
    /// The pending request received its matching reply.
    Replied(Disposition),
    /// The section's new attention state.
    Attention(Section, bool),
    /// An icon registration for the rest of the connection.
    RegisterIcon(u16, IconImage),
    // --- Now tiles and notifications ---
    /// A new Now tile revision with its optional contents.
    Tile(TileRevision, Option<Tile>),
    /// A notification requested by the companion.
    Notify {
        /// The primary display text.
        title: Text<MAX_TITLE>,
        /// The notification body.
        body: Text<MAX_NOTICE>,
        /// The action associated with the control or request.
        action: Option<u16>,
    },
}

impl Host {
    /// Starts the handshake. `expects_view` is true when the manifest declares
    /// a dock section, a Now tile or a clock, so the companion must publish a
    /// first view before the host serves launcher queries and dock requests.
    pub fn starting(generation: u64, until: Tick, expects_view: bool) -> Self {
        Self {
            generation,
            next: Number::new(2).unwrap(),
            phase: HostPhase::Starting(until),
            expects_view,
            revisions: [None; MAX_SECTIONS],
            tiles: [None; MAX_TILES],
            clock: None,
            launcher: None,
        }
    }

    /// Sends a launcher query once initialized. IDs must rise; an older query
    /// gets no message, so its late results are dropped by the host.
    pub fn query(&mut self, id: Number, text: QueryText) -> Result<Option<Message>, Error> {
        if !matches!(self.phase, HostPhase::Ready { .. }) || self.launcher.is_some_and(|old| id <= old) {
            return Ok(None);
        }
        self.launcher = Some(id);
        Ok(Some(Message::V01(Route::Query { id, text })))
    }

    /// Returns the most recent launcher query ID, if any.
    pub fn launcher(&self) -> Option<Number> {
        self.launcher
    }

    /// Past the first view, so launcher queries and requests can be sent.
    pub fn ready(&self) -> bool {
        matches!(self.phase, HostPhase::Ready { .. })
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
                target: Target::Section(Section::FIRST),
                id,
                until,
            }),
        };
        Ok(Some(Message::V01(Route::OpenResult { id, action })))
    }

    /// Returns the exclusive startup or pending request deadline.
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

    /// Begins the handshake after the pipe connects.
    pub fn connected(&mut self, now: Tick, plugin: PluginId) -> Result<Message, Error> {
        let HostPhase::Starting(until) = self.phase else {
            return Err(Error::State);
        };
        if now >= until {
            return Err(Error::Deadline);
        }
        self.phase = HostPhase::Handshake(Request {
            target: Target::Section(Section::FIRST),
            id: INITIALIZE_ID,
            until,
        });
        Ok(Message::V01(Route::Initialize {
            id: INITIALIZE_ID,
            plugin,
        }))
    }

    /// Accepts a message from the current generation before its deadline.
    pub fn received(&mut self, generation: u64, now: Tick, message: Message) -> Result<HostEvent, Error> {
        if generation != self.generation {
            return Err(Error::Stale);
        }
        if self.deadline().is_some_and(|until| now >= until) {
            return Err(Error::Deadline);
        }
        let Message::V01(route) = message;
        let initialized = matches!(self.phase, HostPhase::FirstView(_) | HostPhase::Ready { .. });
        Ok(match route {
            Route::Initialized { id } => {
                let HostPhase::Handshake(request) = self.phase else {
                    return Err(Error::State);
                };
                if request.id != id {
                    return Err(Error::State);
                }
                self.phase = if self.expects_view {
                    HostPhase::FirstView(request.until)
                } else {
                    HostPhase::Ready { pending: None }
                };
                HostEvent::Initialized
            }
            Route::DockView {
                section,
                revision,
                view,
            } if initialized => HostEvent::View(self.record_view(section, revision)?, view),
            Route::Activated { section, id, .. } => {
                HostEvent::Replied(self.finish_request(id, Target::Section(section))?)
            }
            // --- Now tiles and notifications ---
            Route::TileView { tile, revision, view } if initialized => {
                let current = &mut self.tiles[tile.index()];
                if current.is_some_and(|current| revision <= current) {
                    return Err(Error::State);
                }
                *current = Some(revision);
                if matches!(self.phase, HostPhase::FirstView(_)) {
                    self.phase = HostPhase::Ready { pending: None };
                }
                HostEvent::Tile(
                    TileRevision {
                        generation,
                        tile,
                        number: revision,
                    },
                    view,
                )
            }
            Route::Notify { title, body, action } if initialized => HostEvent::Notify { title, body, action },
            Route::TileActivated { tile, id, .. } => HostEvent::Replied(self.finish_request(id, Target::Tile(tile))?),
            Route::ClockView { revision, face } if initialized => {
                if self.clock.is_some_and(|current| revision <= current) {
                    return Err(Error::State);
                }
                self.clock = Some(revision);
                if matches!(self.phase, HostPhase::FirstView(_)) {
                    self.phase = HostPhase::Ready { pending: None };
                }
                HostEvent::Clock(face)
            }
            Route::ClockActivated { id, .. } => HostEvent::Replied(self.finish_request(id, Target::Clock)?),
            Route::ShortcutDone { id } => HostEvent::Replied(self.finish_request(id, Target::Shortcut)?),
            Route::NotificationActivated { id, .. } => {
                HostEvent::Replied(self.finish_request(id, Target::Notification)?)
            }
            // --- end Now tiles and notifications ---
            Route::Attention { section, active }
                if matches!(self.phase, HostPhase::Ready { .. }) && self.revisions[section.index()].is_some() =>
            {
                HostEvent::Attention(section, active)
            }
            Route::RegisterIcon { id, image } if initialized => HostEvent::RegisterIcon(id, image),
            _ => return Err(Error::State),
        })
    }

    fn record_view(&mut self, section: Section, revision: Number) -> Result<Revision, Error> {
        let current = &mut self.revisions[section.index()];
        if current.is_some_and(|current| revision <= current) {
            return Err(Error::State);
        }
        *current = Some(revision);
        if matches!(self.phase, HostPhase::FirstView(_)) {
            self.phase = HostPhase::Ready { pending: None };
        }
        Ok(Revision {
            generation: self.generation,
            section,
            number: revision,
        })
    }

    fn finish_request(&mut self, id: Number, target: Target) -> Result<Disposition, Error> {
        let HostPhase::Ready { pending: Some(request) } = self.phase else {
            return Err(Error::State);
        };
        if request.id != id || request.target != target {
            return Err(Error::State);
        }
        self.phase = HostPhase::Ready { pending: None };
        Ok(Disposition::Replied(id))
    }

    /// Starts a dock action if the observed revision is still current.
    pub fn activate(
        &mut self,
        observed: Revision,
        action: u16,
        now: Tick,
        until: Tick,
    ) -> Result<Option<Message>, Error> {
        Ok(self
            .request(
                observed.generation,
                Target::Section(observed.section),
                observed.number,
                now,
                until,
            )?
            .map(|(id, revision)| {
                Message::V01(Route::Activate {
                    section: observed.section,
                    id,
                    revision,
                    action,
                })
            }))
    }

    /// A click on a Now tile. Replied to with TileActivated.
    pub fn tile_activate(
        &mut self,
        observed: TileRevision,
        action: u16,
        now: Tick,
        until: Tick,
    ) -> Result<Option<Message>, Error> {
        Ok(self
            .request(
                observed.generation,
                Target::Tile(observed.tile),
                observed.number,
                now,
                until,
            )?
            .map(|(id, revision)| {
                Message::V01(Route::TileActivate {
                    tile: observed.tile,
                    id,
                    revision,
                    action,
                })
            }))
    }

    /// Starts a wheel action if the observed revision is still current.
    pub fn scroll(
        &mut self,
        observed: Revision,
        action: u16,
        notches: NonZeroI16,
        now: Tick,
        until: Tick,
    ) -> Result<Option<Message>, Error> {
        Ok(self
            .request(
                observed.generation,
                Target::Section(observed.section),
                observed.number,
                now,
                until,
            )?
            .map(|(id, revision)| {
                Message::V01(Route::Scroll {
                    section: observed.section,
                    id,
                    revision,
                    action,
                    notches,
                })
            }))
    }

    /// Asks a ready companion to handle a shortcut press by its manifest index.
    /// Like a click, one request is pending at a time; the companion replies
    /// with ShortcutDone.
    pub fn shortcut(&mut self, shortcut: u8, now: Tick, until: Tick) -> Result<Option<Message>, Error> {
        if !matches!(self.phase, HostPhase::Ready { pending: None }) {
            return Ok(None);
        }
        let id = self.start_request(Target::Shortcut, now, until)?;
        Ok(Some(Message::V01(Route::Shortcut { id, shortcut })))
    }

    /// Starts an action for an actionable notification.
    pub fn notification_activate(&mut self, action: u16, now: Tick, until: Tick) -> Result<Option<Message>, Error> {
        if !matches!(self.phase, HostPhase::Ready { pending: None }) {
            return Ok(None);
        }
        let id = self.start_request(Target::Notification, now, until)?;
        Ok(Some(Message::V01(Route::NotificationActivate { id, action })))
    }

    /// Sends input once a companion has announced its clock, including a cleared face.
    pub fn clock_activate(&mut self, input: ClockInput, now: Tick, until: Tick) -> Result<Option<Message>, Error> {
        if self.clock.is_none() || !matches!(self.phase, HostPhase::Ready { pending: None }) {
            return Ok(None);
        }
        let id = self.start_request(Target::Clock, now, until)?;
        Ok(Some(Message::V01(Route::ClockActivate { id, input })))
    }

    fn request(
        &mut self,
        generation: u64,
        target: Target,
        number: Number,
        now: Tick,
        until: Tick,
    ) -> Result<Option<(Number, Number)>, Error> {
        let current = match target {
            Target::Section(section) => self.revisions[section.index()],
            Target::Tile(tile) => self.tiles[tile.index()],
            Target::Clock => self.clock,
            Target::Shortcut | Target::Notification => None,
        };
        if !matches!(self.phase, HostPhase::Ready { pending: None })
            || generation != self.generation
            || current != Some(number)
        {
            return Ok(None);
        }
        let id = self.start_request(target, now, until)?;
        Ok(Some((id, number)))
    }

    fn start_request(&mut self, target: Target, now: Tick, until: Tick) -> Result<Number, Error> {
        if now >= until {
            return Err(Error::Deadline);
        }
        let id = self.next;
        self.next = id.checked_add(1).ok_or(Error::Number)?;
        self.phase = HostPhase::Ready {
            pending: Some(Request { target, id, until }),
        };
        Ok(id)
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

/// The companion-side handshake, revision and request state.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Plugin {
    phase: PluginPhase,
    revisions: [Option<Number>; MAX_SECTIONS],
    tiles: [Option<Number>; MAX_TILES],
    clock: Option<Number>,
    /// The newest launcher query, kept apart from dock request IDs.
    launcher_last: Option<Number>,
    pending_attention: [Option<bool>; MAX_SECTIONS],
}

/// An accepted host message interpreted by the companion.
#[allow(clippy::large_enum_variant)] // Keeps the protocol usable without an allocator.
pub enum PluginEvent {
    /// The handshake request for this package.
    Initialize(Number),
    /// User input on the companion's clock.
    ClockActivate {
        /// The ID that identifies this message's request.
        id: Number,
        /// The clock input and any signed wheel movement.
        input: ClockInput,
    },
    /// The latest effective settings snapshot.
    Settings(Settings),
    /// The latest host appearance and display preferences.
    Environment(Environment),
    /// A dock section action request.
    Activate {
        /// The dock section's manifest index.
        section: Section,
        /// The ID that identifies this message's request.
        id: Number,
        /// The action associated with the control or request.
        action: u16,
        /// Whether the request refers to the companion's current revision.
        current: bool,
    },
    /// A wheel action request for a dock section.
    Scroll {
        /// The dock section's manifest index.
        section: Section,
        /// The ID that identifies this message's request.
        id: Number,
        /// The action associated with the control or request.
        action: u16,
        /// Signed wheel movement in notches.
        notches: NonZeroI16,
        /// Whether the request refers to the companion's current revision.
        current: bool,
    },
    /// A plugin shortcut was pressed, by its manifest index. Reply with
    /// `shortcut_reply`.
    Shortcut {
        /// The ID that identifies this message's request.
        id: Number,
        /// The shortcut's manifest index.
        shortcut: u8,
    },
    // --- Now tiles and notifications ---
    /// An action request for a Now tile.
    TileActivate {
        /// The tile's manifest index.
        tile: TileIndex,
        /// The ID that identifies this message's request.
        id: Number,
        /// The action associated with the control or request.
        action: u16,
        /// Whether the request refers to the companion's current revision.
        current: bool,
    },
    /// An action request for a notification.
    NotificationActivate {
        /// The ID that identifies this message's request.
        id: Number,
        /// The action associated with the control or request.
        action: u16,
    },
    // Launcher events.
    /// A new launcher query.
    Query {
        /// The increasing launcher query ID.
        id: Number,
        /// The typed search text or keyword argument.
        text: QueryText,
    },
    /// An action request for a result of the latest query.
    OpenResult {
        /// The query that produced the selected result.
        id: Number,
        /// The action associated with the control or request.
        action: u16,
    },
}

impl Plugin {
    /// Waits for the host's handshake until the given deadline.
    pub fn connected(until: Tick) -> Self {
        Self {
            phase: PluginPhase::Handshake(until),
            revisions: [None; MAX_SECTIONS],
            tiles: [None; MAX_TILES],
            clock: None,
            launcher_last: None,
            pending_attention: [None; MAX_SECTIONS],
        }
    }

    /// Processes a host message using the configured package ID and request deadline.
    pub fn received(&mut self, now: Tick, until: Tick, expected: &str, message: Message) -> Result<PluginEvent, Error> {
        let Message::V01(route) = message;
        let ready = matches!(self.phase, PluginPhase::Ready { .. });
        Ok(match route {
            Route::Environment(environment) if ready => PluginEvent::Environment(environment),
            Route::Settings(settings) if ready => PluginEvent::Settings(settings),
            Route::Initialize { id, plugin } => {
                let PluginPhase::Handshake(deadline) = self.phase else {
                    return Err(Error::State);
                };
                if now >= deadline {
                    return Err(Error::Deadline);
                }
                if id != INITIALIZE_ID || plugin.as_str() != expected {
                    return Err(Error::State);
                }
                self.phase = PluginPhase::Initializing(Request {
                    target: Target::Section(Section::FIRST),
                    id,
                    until: deadline,
                });
                PluginEvent::Initialize(id)
            }
            // Launcher queries have their own rising ID space, so they never
            // collide with the dock's activate and scroll IDs.
            Route::Query { id, text } if ready && self.launcher_last.is_none_or(|last| id > last) => {
                self.launcher_last = Some(id);
                PluginEvent::Query { id, text }
            }
            Route::OpenResult { id, action } if self.launcher_last == Some(id) => {
                let PluginPhase::Ready { last, pending: None } = self.phase else {
                    return Err(Error::State);
                };
                self.begin_request(
                    now,
                    last,
                    Request {
                        target: Target::Section(Section::FIRST),
                        id,
                        until,
                    },
                )?;
                PluginEvent::OpenResult { id, action }
            }
            Route::Activate {
                section,
                id,
                revision,
                action,
            } => {
                let current = self.begin_control_request(now, until, Target::Section(section), id, revision)?;
                PluginEvent::Activate {
                    section,
                    id,
                    action,
                    current,
                }
            }
            Route::Scroll {
                section,
                id,
                revision,
                action,
                notches,
            } => {
                let current = self.begin_control_request(now, until, Target::Section(section), id, revision)?;
                PluginEvent::Scroll {
                    section,
                    id,
                    action,
                    notches,
                    current,
                }
            }
            Route::ClockActivate { id, input } if self.clock.is_some() && self.accepts_request(id) => {
                self.begin_request(
                    now,
                    id,
                    Request {
                        target: Target::Clock,
                        id,
                        until,
                    },
                )?;
                PluginEvent::ClockActivate { id, input }
            }
            Route::Shortcut { id, shortcut } if self.accepts_request(id) => {
                self.begin_request(
                    now,
                    id,
                    Request {
                        target: Target::Shortcut,
                        id,
                        until,
                    },
                )?;
                PluginEvent::Shortcut { id, shortcut }
            }
            Route::NotificationActivate { id, action } if self.accepts_request(id) => {
                self.begin_request(
                    now,
                    id,
                    Request {
                        target: Target::Notification,
                        id,
                        until,
                    },
                )?;
                PluginEvent::NotificationActivate { id, action }
            }
            Route::TileActivate {
                tile,
                id,
                revision,
                action,
            } => {
                let current = self.begin_control_request(now, until, Target::Tile(tile), id, revision)?;
                PluginEvent::TileActivate {
                    tile,
                    id,
                    action,
                    current,
                }
            }
            _ => return Err(Error::State),
        })
    }

    fn accepts_request(&self, id: Number) -> bool {
        matches!(self.phase, PluginPhase::Ready { last, pending: None } if id > last)
    }

    fn begin_control_request(
        &mut self,
        now: Tick,
        until: Tick,
        target: Target,
        id: Number,
        revision: Number,
    ) -> Result<bool, Error> {
        let current = match target {
            Target::Section(section) => self.revisions[section.index()],
            Target::Tile(tile) => self.tiles[tile.index()],
            Target::Clock => self.clock,
            Target::Shortcut | Target::Notification => None,
        };
        if current.is_none() || !self.accepts_request(id) {
            return Err(Error::State);
        }
        self.begin_request(now, id, Request { target, id, until })?;
        Ok(current == Some(revision))
    }

    fn begin_request(&mut self, now: Tick, last: Number, request: Request) -> Result<(), Error> {
        if now >= request.until {
            return Err(Error::Deadline);
        }
        self.phase = PluginPhase::Ready {
            last,
            pending: Some(request),
        };
        Ok(())
    }

    /// Answers a Shortcut request. The host accepts it while its request is pending.
    pub fn shortcut_reply(&mut self, now: Tick, id: Number) -> Result<Message, Error> {
        let PluginPhase::Ready {
            last,
            pending: Some(request),
        } = self.phase
        else {
            return Err(Error::State);
        };
        if now >= request.until {
            return Err(Error::Deadline);
        }
        if request.id != id || request.target != Target::Shortcut {
            return Err(Error::State);
        }
        self.phase = PluginPhase::Ready { last, pending: None };
        Ok(Message::V01(Route::ShortcutDone { id }))
    }

    /// Answers initialization or the matching pending action before its deadline.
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
                match request.target {
                    Target::Section(section) => Route::Activated { section, id, accepted },
                    Target::Tile(tile) => Route::TileActivated { tile, id, accepted },
                    Target::Clock => Route::ClockActivated { id, accepted },
                    Target::Notification => Route::NotificationActivated { id, accepted },
                    Target::Shortcut => return Err(Error::State),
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

    /// Publishes or withdraws a clock face with the next revision.
    pub fn clock_view(&mut self, face: Option<ClockFace>) -> Result<Message, Error> {
        if !matches!(self.phase, PluginPhase::Ready { .. }) {
            return Err(Error::State);
        }
        if face
            .as_ref()
            .and_then(|face| face.progress)
            .is_some_and(|value| value > crate::PROGRESS_STEPS)
        {
            return Err(Error::Number);
        }
        let revision = match self.clock {
            Some(previous) => previous.checked_add(1).ok_or(Error::Number)?,
            None => Number::MIN,
        };
        self.clock = Some(revision);
        Ok(Message::V01(Route::ClockView { revision, face }))
    }

    /// Publishes or hides the first dock section.
    pub fn view(&mut self, view: Option<DockView>) -> Result<Message, Error> {
        self.section_view(Section::FIRST, view)
    }

    /// Publishes or hides a section with the next revision.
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

    /// Requests or clears attention for the first dock section.
    pub fn attention(&mut self, active: bool) -> Result<Option<Message>, Error> {
        self.section_attention(Section::FIRST, active)
    }

    /// Before the section's first view, stores its latest attention request.
    /// After sending a view, send any message returned by `take_attention`.
    pub fn section_attention(&mut self, section: Section, active: bool) -> Result<Option<Message>, Error> {
        if matches!(self.phase, PluginPhase::Closed) {
            return Err(Error::State);
        }
        self.pending_attention[section.index()] = Some(active);
        Ok(self.take_attention(section))
    }

    /// Takes the queued request once the section has published a view.
    pub fn take_attention(&mut self, section: Section) -> Option<Message> {
        if !matches!(self.phase, PluginPhase::Ready { .. }) || self.revisions[section.index()].is_none() {
            return None;
        }
        self.pending_attention[section.index()]
            .take()
            .map(|active| Message::V01(Route::Attention { section, active }))
    }

    /// Builds an icon registration message after initialization.
    pub fn register_icon(&self, id: u16, image: IconImage) -> Result<Message, Error> {
        if !matches!(self.phase, PluginPhase::Ready { .. }) {
            return Err(Error::State);
        }
        Ok(Message::V01(Route::RegisterIcon { id, image }))
    }

    // --- Now tiles and notifications ---

    /// Publishes or hides a Now tile with the next revision.
    pub fn tile_view(&mut self, tile: TileIndex, view: Option<Tile>) -> Result<Message, Error> {
        if !matches!(self.phase, PluginPhase::Ready { .. }) {
            return Err(Error::State);
        }
        let current = &mut self.tiles[tile.index()];
        let revision = match *current {
            Some(previous) => previous.checked_add(1).ok_or(Error::Number)?,
            None => Number::MIN,
        };
        *current = Some(revision);
        Ok(Message::V01(Route::TileView { tile, revision, view }))
    }

    /// Builds a notification with an optional action after initialization.
    pub fn notify(
        &self,
        title: Text<MAX_TITLE>,
        body: Text<MAX_NOTICE>,
        action: Option<u16>,
    ) -> Result<Message, Error> {
        if !matches!(self.phase, PluginPhase::Ready { .. }) {
            return Err(Error::State);
        }
        Ok(Message::V01(Route::Notify { title, body, action }))
    }

    // --- end Now tiles and notifications ---

    /// Closes the connection and settles any pending request once.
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

#[cfg(kani)]
mod proofs {
    use super::*;

    // The startup and revision proof exercises the transition into Ready.
    // Seed that state here so each check ends one real request without keeping
    // the handshake and view messages in the same CBMC program.
    fn ready() -> (Host, Revision) {
        let generation = kani::any();
        let mut host = Host::starting(generation, 10, true);
        host.phase = HostPhase::Ready { pending: None };
        host.revisions[Section::FIRST.index()] = Some(Number::MIN);
        let revision = Revision {
            generation,
            section: Section::FIRST,
            number: Number::MIN,
        };
        (host, revision)
    }

    fn activate(host: &mut Host, revision: Revision) -> Number {
        let Some(Message::V01(Route::Activate { id, .. })) = host.activate(revision, kani::any(), 3, 10).unwrap()
        else {
            unreachable!()
        };
        assert!(host.activate(revision, 0, 5, 10).unwrap().is_none());
        id
    }

    fn reply(id: Number) -> Message {
        Message::V01(Route::Activated {
            section: Section::FIRST,
            id,
            accepted: true,
        })
    }

    #[kani::proof]
    fn section_revisions_are_independent() {
        let mut host = Host::starting(1, 10, true);
        host.phase = HostPhase::FirstView(10);
        let first = Section::FIRST;
        let second = Section::new(1).unwrap();
        let revision = Number::new(kani::any()).unwrap_or(Number::MIN);
        let observed = host.record_view(first, revision).unwrap();
        assert!(matches!(host.phase, HostPhase::Ready { pending: None }));
        assert!(host.record_view(second, revision).is_ok());
        assert_eq!(host.record_view(first, revision), Err(Error::State));
        let id = host.start_request(Target::Section(observed.section), 4, 10).unwrap();
        assert_eq!(host.finish_request(id, Target::Section(second)), Err(Error::State));
        assert_eq!(
            host.finish_request(id, Target::Section(first)),
            Ok(Disposition::Replied(id))
        );
    }

    #[kani::proof]
    fn shortcut_replies_match_only_shortcuts() {
        let (mut host, revision) = ready();
        let id = activate(&mut host, revision);
        assert!(matches!(
            host.received(revision.generation, 5, Message::V01(Route::ShortcutDone { id })),
            Err(Error::State)
        ));
        assert!(matches!(
            host.received(revision.generation, 5, reply(id)),
            Ok(HostEvent::Replied(_))
        ));
        let Some(Message::V01(Route::Shortcut { id, .. })) = host.shortcut(0, 5, 10).unwrap() else {
            unreachable!()
        };
        assert!(matches!(
            host.received(revision.generation, 6, reply(id)),
            Err(Error::State)
        ));
        assert!(matches!(
            host.received(revision.generation, 6, Message::V01(Route::ShortcutDone { id })),
            Ok(HostEvent::Replied(_))
        ));
    }

    #[kani::proof]
    fn lifecycle_replied_once() {
        let (mut host, revision) = ready();
        let id = activate(&mut host, revision);
        assert!(matches!(
            host.received(revision.generation, 5, reply(id)),
            Ok(HostEvent::Replied(Disposition::Replied(got))) if got == id
        ));
        assert!(matches!(
            host.received(revision.generation, 6, reply(id)),
            Err(Error::State)
        ));
        assert!(host.close(6).is_none());
    }

    #[kani::proof]
    fn lifecycle_canceled_once() {
        let (mut host, revision) = ready();
        let id = activate(&mut host, revision);
        assert!(host.close(5) == Some(Disposition::Canceled(id)));
        assert!(matches!(
            host.received(revision.generation, 6, reply(id)),
            Err(Error::State)
        ));
        assert!(host.close(11).is_none());
    }

    #[kani::proof]
    fn lifecycle_timed_out_once() {
        let (mut host, revision) = ready();
        let id = activate(&mut host, revision);
        assert!(matches!(
            host.received(revision.generation, 10, reply(id)),
            Err(Error::Deadline)
        ));
        assert!(host.close(10) == Some(Disposition::TimedOut(id)));
        assert!(host.close(11).is_none());
    }

    #[kani::proof]
    fn lifecycle_rejects_a_stale_generation() {
        let (mut host, revision) = ready();
        let id = activate(&mut host, revision);
        assert!(matches!(
            host.received(revision.generation ^ 1, 5, reply(id)),
            Err(Error::Stale)
        ));
        assert!(host.close(5) == Some(Disposition::Canceled(id)));
    }
}
