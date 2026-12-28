//! Two generations, one action per generation, and two packets per queue.
//! Healthy boot assumes enabled protocol steps run before the deadline.
//! Under faults, let deadlines win even if a reply is already queued.

use stateright::{Checker, Model, Property};
use std::collections::VecDeque;
use wisp_plugin_api::{
    ClockInput, Message, Number, PluginId, Route,
    lifecycle::{Disposition, Host, HostEvent, Plugin, PluginEvent, Revision},
};

const LIMIT: usize = 2;
const ID: &str = "fixture@wisp";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Packet {
    Init(Number),
    InitAck(Number),
    View(Number),
    Call(Number, Number),
    Ack(Number),
    ClockView(Number),
    ClockCall(Number, ClockInput),
    ClockAck(Number),
}

impl Packet {
    fn wire(self) -> Message {
        Message::V01(match self {
            Self::Init(id) => Route::Initialize {
                id,
                plugin: PluginId::parse(ID).unwrap(),
            },
            Self::InitAck(id) => Route::Initialized { id },
            Self::View(revision) => Route::DockView {
                section: wisp_plugin_api::Section::FIRST,
                revision,
                view: None,
            },
            Self::Call(id, revision) => Route::Activate {
                section: wisp_plugin_api::Section::FIRST,
                id,
                revision,
                action: 1,
            },
            Self::ClockView(revision) => Route::ClockView { revision, face: None },
            Self::ClockCall(id, input) => Route::ClockActivate { id, input },
            Self::ClockAck(id) => Route::ClockActivated { id, accepted: true },
            Self::Ack(id) => Route::Activated {
                section: wisp_plugin_api::Section::FIRST,
                id,
                accepted: true,
            },
        })
    }

    fn from_wire(message: Message) -> Self {
        let Message::V01(route) = message;
        match route {
            Route::Initialize { id, .. } => Self::Init(id),
            Route::Initialized { id } => Self::InitAck(id),
            Route::DockView {
                section: wisp_plugin_api::Section::FIRST,
                revision,
                view: None,
            } => Self::View(revision),
            Route::Activate {
                section: wisp_plugin_api::Section::FIRST,
                id,
                revision,
                action: 1,
            } => Self::Call(id, revision),
            Route::Activated {
                section: wisp_plugin_api::Section::FIRST,
                id,
                accepted: true,
            } => Self::Ack(id),
            Route::ClockView { revision, face: None } => Self::ClockView(revision),
            Route::ClockActivate { id, input } => Self::ClockCall(id, input),
            Route::ClockActivated { id, accepted: true } => Self::ClockAck(id),
            _ => panic!("unexpected fixture route"),
        }
    }
}

type Envelope = (u64, Packet);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Request {
    #[default]
    Never,
    Pending(Number),
    Done(Disposition),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Child {
    Running,
    Hung,
    Crashed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Seen {
    Section(Revision),
    Clock,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct State {
    generation: u64,
    now: u64,
    enabled: bool,
    // Job, host worker, pipe and process/reader, grouped by the point where
    // the OS permits each one to exist. They are all gone after FinishClose.
    resources: u8,
    child: Option<Child>,
    host: Option<Host>,
    plugin: Option<Plugin>,
    to_host: VecDeque<Envelope>,
    to_plugin: VecDeque<Envelope>,
    reply: Option<Number>,
    may_publish: bool,
    seen: Option<Seen>,
    requests: [Request; 2],
    invalid_application: bool,
    duplicate_terminal: bool,
    stale_delivery: bool,
    disabled_delivery: bool,
    timed_out: bool,
    crashed: bool,
}

impl State {
    fn enable(&mut self) {
        self.generation += 1;
        self.enabled = true;
        self.resources = 0b0111;
        self.host = Some(Host::starting(self.generation, self.now + 2, true));
    }

    fn terminal(&mut self, from: u64, disposition: Disposition) {
        let id = match disposition {
            Disposition::Replied(id) | Disposition::TimedOut(id) | Disposition::Canceled(id) => id,
        };
        // The handshake has its own deadline and reserved request ID.
        if id == Number::MIN {
            return;
        }
        let outcome = &mut self.requests[from as usize - 1];
        self.duplicate_terminal |= !matches!(outcome, Request::Pending(sent) if *sent == id);
        *outcome = Request::Done(disposition);
    }

    fn close(&mut self) {
        self.enabled = false;
        self.seen = None;
        if let Some(outcome) = self.host.as_mut().unwrap().close(self.now) {
            self.terminal(self.generation, outcome);
        }
        if let Some(plugin) = &mut self.plugin {
            plugin.close(self.now);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Step {
    Enable,
    Connect,
    DeliverToPlugin,
    Reply,
    Publish,
    DeliverToHost,
    Click,
    Crash,
    Hang,
    Deadline,
    Disable,
    FinishClose,
}

#[derive(Clone, Copy)]
enum ScenarioKind {
    Faults,
    Healthy,
    Closing,
    HungStartup,
    HungRequest,
}

struct Scenario {
    kind: ScenarioKind,
    clock: Option<ClockInput>,
}

impl Model for Scenario {
    type State = State;
    type Action = Step;

    fn init_states(&self) -> Vec<State> {
        let mut state = State::default();
        if !matches!(self.kind, ScenarioKind::Faults) {
            state.enable();
        }
        match self.kind {
            ScenarioKind::Closing => state.close(),
            ScenarioKind::HungStartup => {
                state = self.next_state(&state, Step::Connect).unwrap();
                state = self.next_state(&state, Step::Hang).unwrap();
            }
            ScenarioKind::HungRequest => {
                for step in [
                    Step::Connect,
                    Step::DeliverToPlugin,
                    Step::Reply,
                    Step::DeliverToHost,
                    Step::Publish,
                    Step::DeliverToHost,
                    Step::Click,
                    Step::Hang,
                ] {
                    state = self.next_state(&state, step).unwrap();
                }
            }
            _ => {}
        }
        vec![state]
    }

    fn actions(&self, state: &State, actions: &mut Vec<Step>) {
        if state.enabled && matches!(self.kind, ScenarioKind::HungStartup | ScenarioKind::HungRequest) {
            actions.push(Step::Deadline);
            return;
        }
        if matches!(self.kind, ScenarioKind::Faults) && state.resources == 0 && state.generation < LIMIT as u64 {
            actions.push(Step::Enable);
        }
        if let Some(&(generation, _)) = state.to_plugin.front()
            && (!state.enabled
                || generation != state.generation
                || (state.child == Some(Child::Running) && state.reply.is_none()))
        {
            actions.push(Step::DeliverToPlugin);
        }
        if !state.to_host.is_empty() {
            actions.push(Step::DeliverToHost);
        }
        if !state.enabled {
            if state.resources != 0 {
                actions.push(Step::FinishClose);
            }
            return;
        }
        if state.child.is_none() && state.to_plugin.len() < LIMIT {
            actions.push(Step::Connect);
        }
        if state.child == Some(Child::Running) && state.to_host.len() < LIMIT {
            if state.reply.is_some() {
                actions.push(Step::Reply);
            }
            if state.reply.is_none() && state.may_publish {
                actions.push(Step::Publish);
            }
        }
        if state.seen.is_some()
            && state.requests[state.generation as usize - 1] == Request::Never
            && state.to_plugin.len() < LIMIT
        {
            actions.push(Step::Click);
        }
        if matches!(self.kind, ScenarioKind::Faults) {
            if state.child == Some(Child::Running) {
                actions.push(Step::Crash);
                actions.push(Step::Hang);
            }
            if state.host.as_ref().unwrap().deadline().is_some() {
                actions.push(Step::Deadline);
            }
            actions.push(Step::Disable);
        }
    }

    fn next_state(&self, last: &State, action: Step) -> Option<State> {
        let mut state = last.clone();
        let generation = state.generation;
        match action {
            Step::Enable => state.enable(),
            Step::Connect => {
                state.child = Some(Child::Running);
                state.resources = 0b1_1111;
                state.plugin = Some(Plugin::connected(state.now + 2));
                let route = state
                    .host
                    .as_mut()
                    .unwrap()
                    .connected(state.now, PluginId::parse(ID).unwrap())
                    .unwrap();
                state.to_plugin.push_back((generation, Packet::from_wire(route)));
            }
            Step::DeliverToPlugin => {
                let (from, packet) = state.to_plugin.pop_front().unwrap();
                if state.enabled && from == generation {
                    let plugin = state.plugin.as_mut().unwrap();
                    let event = plugin.received(state.now, state.now + 2, ID, packet.wire()).unwrap();
                    state.reply = Some(match event {
                        PluginEvent::Initialize(id)
                        | PluginEvent::Activate { id, .. }
                        | PluginEvent::ClockActivate { id, .. } => id,
                        PluginEvent::Settings(_)
                        | PluginEvent::Environment(_)
                        | PluginEvent::Scroll { .. }
                        | PluginEvent::Shortcut { .. }
                        | PluginEvent::TileActivate { .. }
                        | PluginEvent::Query { .. } => {
                            return None;
                        }
                        PluginEvent::OpenResult { id, .. } | PluginEvent::NotificationActivate { id, .. } => id,
                    });
                }
            }
            Step::Reply => {
                let id = state.reply.take().unwrap();
                let route = state.plugin.as_mut().unwrap().reply(state.now, id, true).unwrap();
                state.to_host.push_back((generation, Packet::from_wire(route)));
                state.may_publish |= id == Number::MIN;
            }
            Step::Publish => {
                let plugin = state.plugin.as_mut().unwrap();
                let route = if self.clock.is_some() {
                    plugin.clock_view(None)
                } else {
                    plugin.view(None)
                }
                .unwrap();
                state.to_host.push_back((generation, Packet::from_wire(route)));
                state.may_publish = false;
            }
            Step::DeliverToHost => {
                let (from, packet) = state.to_host.pop_front().unwrap();
                state.stale_delivery |= state.enabled && from != generation;
                state.disabled_delivery |= !state.enabled;
                if let Some(host) = &mut state.host
                    && let Ok(event) = host.received(from, state.now, packet.wire())
                {
                    state.invalid_application |= !state.enabled || from != generation;
                    match event {
                        HostEvent::View(revision, _) => state.seen = Some(Seen::Section(revision)),
                        HostEvent::Clock(_) => state.seen = Some(Seen::Clock),
                        HostEvent::Replied(outcome) => state.terminal(from, outcome),
                        HostEvent::Initialized => {}
                        HostEvent::Attention(..)
                        | HostEvent::RegisterIcon(..)
                        | HostEvent::Tile(..)
                        | HostEvent::Notify { .. } => return None,
                    }
                }
            }
            Step::Click => {
                let host = state.host.as_mut().unwrap();
                let route = match state.seen.unwrap() {
                    Seen::Clock => host.clock_activate(self.clock.unwrap(), state.now, state.now + 2),
                    Seen::Section(revision) => host.activate(revision, 1, state.now, state.now + 2),
                }
                .unwrap()
                .unwrap();
                let packet = Packet::from_wire(route);
                let (Packet::Call(id, _) | Packet::ClockCall(id, _)) = packet else {
                    unreachable!()
                };
                state.requests[generation as usize - 1] = Request::Pending(id);
                state.to_plugin.push_back((generation, packet));
            }
            Step::Crash => {
                state.child = Some(Child::Crashed);
                state.crashed = true;
                state.close();
            }
            Step::Hang => state.child = Some(Child::Hung),
            Step::Deadline => {
                state.now = state.host.as_ref().unwrap().deadline().unwrap();
                state.timed_out |= state.child == Some(Child::Hung);
                state.close();
            }
            Step::Disable => state.close(),
            Step::FinishClose => {
                state.host = None;
                state.plugin = None;
                state.resources = 0;
                state.child = None;
                state.reply = None;
                state.may_publish = false;
            }
        }
        Some(state)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        match self.kind {
            ScenarioKind::Faults => vec![
                Property::always("an old or disabled generation never applies", |_, s: &State| {
                    !s.invalid_application
                }),
                Property::always(
                    "accepted request is pending or resolved exactly once",
                    |_, s: &State| {
                        !s.duplicate_terminal
                            && (s.enabled || !s.requests.iter().any(|value| matches!(value, Request::Pending(_))))
                    },
                ),
                Property::always("queues stay bounded", |_, s: &State| {
                    s.to_host.len() <= LIMIT && s.to_plugin.len() <= LIMIT
                }),
                Property::always("disabled and torn down has no child, worker or pipe", |_, s: &State| {
                    s.resources != 0 || (!s.enabled && s.child.is_none() && s.host.is_none() && s.plugin.is_none())
                }),
                Property::sometimes("exercises stale delivery", |_, s: &State| s.stale_delivery),
                Property::sometimes("exercises disabled delivery", |_, s: &State| s.disabled_delivery),
                Property::sometimes("hang reaches timeout and cleanup", |_, s: &State| {
                    s.timed_out && s.resources == 0
                }),
                Property::sometimes("crash reaches cleanup", |_, s: &State| s.crashed && s.resources == 0),
                Property::sometimes("request receives reply", |_, s: &State| {
                    s.requests
                        .iter()
                        .any(|v| matches!(v, Request::Done(Disposition::Replied(_))))
                }),
                Property::sometimes("request times out", |_, s: &State| {
                    s.requests
                        .iter()
                        .any(|v| matches!(v, Request::Done(Disposition::TimedOut(_))))
                }),
                Property::sometimes("request is canceled", |_, s: &State| {
                    s.requests
                        .iter()
                        .any(|v| matches!(v, Request::Done(Disposition::Canceled(_))))
                }),
            ],
            ScenarioKind::Healthy => vec![Property::eventually("healthy boot reaches ready", |_, s: &State| {
                s.seen.is_some()
            })],
            ScenarioKind::HungStartup => vec![Property::eventually("hung startup reaches cleanup", |_, s: &State| {
                s.resources == 0
            })],
            ScenarioKind::HungRequest => vec![Property::eventually(
                "hung action times out and reaches cleanup",
                |_, s: &State| s.resources == 0 && matches!(s.requests[0], Request::Done(Disposition::TimedOut(_))),
            )],
            ScenarioKind::Closing => vec![Property::eventually("closing reaches cleanup", |_, s: &State| {
                s.resources == 0
            })],
        }
    }
}

#[test]
fn model_checks_interleavings_and_progress() {
    for kind in [
        ScenarioKind::Faults,
        ScenarioKind::Healthy,
        ScenarioKind::Closing,
        ScenarioKind::HungStartup,
        ScenarioKind::HungRequest,
    ] {
        for clock in [
            None,
            Some(ClockInput::Click),
            Some(ClockInput::Scroll(core::num::NonZeroI16::MIN)),
        ] {
            let checker = Scenario { kind, clock }.checker().spawn_bfs().join();
            checker.assert_properties();
            eprintln!(
                "Plugin lifecycle model explored {} unique states",
                checker.unique_state_count()
            );
        }
    }
}
