//! The machines there are: this one, and those that Tailscale knows.

use std::{
    fs::{self, File, TryLockError},
    net::SocketAddr,
    thread,
    time::{Duration, Instant},
};

use crate::{
    choose::choose,
    client::{self, Machine},
    failure::{Failure, Result},
    follow::say,
    list::table,
    machine::MachineConfig,
    places::Places,
    tailnet::{self, Peer, Tailnet},
    turn,
    wire::{Listed, Offer, PORT, Request, Spec},
};

/// Also a name for this machine, whatever it is called.
const HERE: &str = "here";
const CHOOSING_WAIT: Duration = Duration::from_secs(10);
const LOOK_EVERY: Duration = Duration::from_millis(10);

impl Machine {
    fn of(peer: &Peer) -> Self {
        Self::There { name: peer.name.clone(), address: SocketAddr::new(peer.address, PORT) }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Here => HERE,
            Self::There { name, .. } => name,
        }
    }
}

/// This machine first, and then the others that may be given work without being asked for by name.
fn all(places: &Places, net: Option<&Tailnet>) -> Vec<Machine> {
    let also = MachineConfig::read(places).also_use;
    let peers = net.into_iter().flat_map(|net| &net.peers);
    let usable =
        peers.filter(|peer| peer.is_own || also.iter().any(|name| name.eq_ignore_ascii_case(&peer.name)));
    [Machine::Here].into_iter().chain(usable.map(Machine::of)).collect()
}

/// The machine with this name. Being asked for, it can be anybody's.
pub fn named(name: &str) -> Result<Machine> {
    let net = tailnet::read();
    let is_it = |other: &str| other.eq_ignore_ascii_case(name);
    if is_it(HERE) || net.as_ref().is_some_and(|net| is_it(&net.name)) {
        return Ok(Machine::Here);
    }
    let Some(net) = net else {
        return Err(Failure::Refused(format!("{name} cannot be found: Tailscale does not run here")));
    };
    net.peers.iter().find(|peer| is_it(&peer.name)).map(Machine::of).ok_or_else(|| {
        let names: Vec<&str> = net.peers.iter().map(|peer| peer.name.as_str()).collect();
        Failure::Refused(format!("{name} is not online. There is: here, {}", names.join(", ")))
    })
}

/// Ask all of them at the same time. Each answers by itself, or not.
fn ask_all<A: Send>(machines: &[Machine], ask: impl Fn(&Machine) -> Result<A> + Sync) -> Vec<Result<A>> {
    thread::scope(|scope| {
        let asked: Vec<_> = machines.iter().map(|machine| scope.spawn(|| ask(machine))).collect();
        let lost = || Err(Failure::Refused("it could not be asked".into()));
        asked.into_iter().map(|asked| asked.join().unwrap_or_else(|_| lost())).collect()
    })
}

fn offer_of(places: &Places, machine: &Machine, environment: &str) -> Result<Offer> {
    client::ask(places, machine, &Request::Offer { environment: environment.to_owned() })
}

/// Held by a job while it chooses, and until the machine it chose counts it. Those that start together would
/// otherwise all see the same free slot.
pub struct Choosing {
    _lock: Option<File>,
}

impl Choosing {
    fn wait(places: &Places) -> Self {
        let lock = fs::create_dir_all(&places.state).and_then(|()| File::create(places.choosing()));
        let since = Instant::now();
        let is_held = |lock: &File| loop {
            match lock.try_lock() {
                Ok(()) => return true,
                // It is only to choose better: a job does not wait for it for long.
                Err(TryLockError::WouldBlock) if since.elapsed() < CHOOSING_WAIT => thread::sleep(LOOK_EVERY),
                Err(_) => return false,
            }
        };
        Self { _lock: lock.ok().filter(is_held) }
    }
}

/// The machine for a job: the one that was asked for, or else the best.
pub fn pick(places: &Places, on: Option<&str>, spec: &Spec) -> Result<(Machine, Choosing)> {
    if let Some(name) = on {
        return named(name).map(|machine| (machine, Choosing { _lock: None }));
    }
    let mut machines = all(places, tailnet::read().as_ref());
    if machines.len() == 1 {
        return Ok((Machine::Here, Choosing { _lock: None }));
    }
    let choosing = Choosing::wait(places);
    let environment = turn::name_of(&spec.environment);
    let offers = ask_all(&machines, |machine| offer_of(places, machine, &environment));
    // One that does not answer takes no jobs. It can well have no offload.
    let offers: Vec<Offer> = offers.into_iter().map(|offer| offer.unwrap_or_else(Offer::none)).collect();
    // When none can, this one says why not, or can do it after all, more slowly: another architecture, say.
    let chosen = choose(&offers, spec.arch.as_deref()).unwrap_or(0);
    Ok((machines.swap_remove(chosen), choosing))
}

/// The jobs of each machine that answers.
pub fn jobs(places: &Places, on: Option<&str>) -> Result<Vec<(Machine, Vec<Listed>)>> {
    let machines = match on {
        Some(name) => vec![named(name)?],
        None => all(places, tailnet::read().as_ref()),
    };
    let listed = ask_all(&machines, |machine| client::ask(places, machine, &Request::List));
    let mut found = Vec::new();
    for (machine, listed) in machines.into_iter().zip(listed) {
        match listed {
            Ok(jobs) => found.push((machine, jobs)),
            Err(failure) if on.is_some() || machine == Machine::Here => return Err(failure),
            Err(_) => (),
        }
    }
    Ok(found)
}

/// Where a job is, when that was not said.
pub fn that_has(places: &Places, on: Option<&str>, id: &str) -> Result<Machine> {
    if let Some(name) = on {
        return named(name);
    }
    let has = |jobs: &[Listed]| jobs.iter().any(|job| job.summary.id == id);
    // Mostly it is here, and then no other needs to be asked.
    if has(&client::ask::<Vec<Listed>>(places, &Machine::Here, &Request::List)?) {
        return Ok(Machine::Here);
    }
    let found = jobs(places, None)?.into_iter().find(|(_, jobs)| has(jobs));
    found.map(|(machine, _)| machine).ok_or_else(|| Failure::Refused(format!("there is no job {id}")))
}

/// Show what each machine offers.
pub fn show(places: &Places) {
    let net = tailnet::read();
    if net.is_none() {
        say("Tailscale does not run here, so there is only this machine");
    }
    let machines = all(places, net.as_ref());
    let offers = ask_all(&machines, |machine| offer_of(places, machine, ""));
    let rows: Vec<Vec<String>> =
        machines.iter().zip(&offers).map(|(machine, offer)| row(machine, offer)).collect();
    table(&rows).iter().for_each(|line| println!("{line}"));
}

fn row(machine: &Machine, offer: &Result<Offer>) -> Vec<String> {
    let name = machine.name().to_owned();
    match offer {
        Ok(Offer { problem: Some(problem), .. }) => {
            vec![name, problem.lines().next().unwrap_or("").trim_end_matches(':').to_owned()]
        }
        Ok(Offer { slots: 0, .. }) => vec![name, "takes no jobs".into()],
        Ok(offer) => vec![
            name,
            format!("{} of {} slots free", offer.slots.saturating_sub(offer.jobs), offer.slots),
            format!("{} waiting", offer.jobs.saturating_sub(offer.slots)),
            format!("load {:.0}%", offer.load * 100.0),
            offer.arch.clone(),
        ],
        Err(Failure::Io { .. }) => vec![name, "does not answer".into()],
        Err(failure) => {
            let said = failure.to_string();
            let problem = said.strip_prefix(&format!("{name}: ")).unwrap_or(&said).to_owned();
            vec![name, problem]
        }
    }
}
