//! Taking jobs from other machines, over Tailscale and nothing else.

use std::{
    io::{self, BufReader, BufWriter},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::Duration,
};

use crate::{
    machine::MachineConfig,
    service::{Caller, Service},
    tailnet::{self, Who},
    wire::{self, PORT, PROTOCOL, Welcome},
};

/// Tailscale can start later than the service, and a person can decide to share later.
const TRY_AGAIN: Duration = Duration::from_secs(5);
/// How long a caller can be silent while it says what it wants.
const SILENCE: Duration = Duration::from_secs(120);

/// Listen for as long as the service runs, whenever this machine is shared.
pub fn listen(service: &Arc<Service>) {
    let mut said = None;
    loop {
        if MachineConfig::read(&service.places).shared
            && let Some(address) = tailnet::read().and_then(|net| net.addresses.first().copied())
        {
            let address = SocketAddr::new(address, PORT);
            let problem = match TcpListener::bind(address) {
                Ok(listener) => {
                    eprintln!("offload: taking jobs of other machines on {address}");
                    said = None;
                    take_from(&listener, service)
                }
                Err(error) => error,
            };
            let line = format!("offload: {address} cannot be listened on: {problem}");
            if said.as_ref() != Some(&line) {
                eprintln!("{line}");
                said = Some(line);
            }
        }
        thread::sleep(TRY_AGAIN);
    }
}

/// Answers why it could not go on.
fn take_from(listener: &TcpListener, service: &Arc<Service>) -> io::Error {
    loop {
        match listener.accept() {
            Ok((stream, from)) => {
                let service = service.clone();
                thread::spawn(move || {
                    // A caller that is gone is no problem of the service: its job goes on.
                    let _ = answer(&service, &stream, from);
                });
            }
            // Of that one caller.
            Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => (),
            Err(error) => return error,
        }
    }
}

fn answer(service: &Arc<Service>, stream: &TcpStream, from: SocketAddr) -> io::Result<()> {
    wire::keep_alive(stream)?;
    stream.set_read_timeout(Some(SILENCE))?;
    let mut output = BufWriter::new(stream.try_clone()?);
    // Before anything it says is read.
    match admitted(service, from) {
        Ok(caller) => service.answer(&caller, &mut BufReader::new(stream), &mut output),
        Err(problem) => {
            let turned_away = Some(problem.into());
            wire::send(
                &mut output,
                &Welcome { protocol: PROTOCOL, build: String::new(), idle: false, turned_away },
            )
        }
    }
}

fn admitted(service: &Service, from: SocketAddr) -> Result<Caller, &'static str> {
    let config = MachineConfig::read(&service.places);
    if !config.shared {
        return Err("it does not take jobs of other machines");
    }
    let net = tailnet::read().ok_or("it cannot ask Tailscale who calls")?;
    // Any user of this machine could do that. The service's own user has the socket.
    if net.addresses.contains(&from.ip()) {
        return Err("it was called from itself");
    }
    let who = tailnet::who_is(from).ok_or("it does not know who calls")?;
    let is_owner = net.owner.is_some() && who.owner == net.owner;
    if is_owner || is_allowed(&config.allow, &who) {
        Ok(Caller::Elsewhere { machine: who.machine, names: who.names, is_owner })
    } else {
        Err("it does not let you in: its owner can, with allow in machine.toml")
    }
}

fn is_allowed(allow: &[String], who: &Who) -> bool {
    who.names.iter().any(|name| allow.iter().any(|allowed| allowed.eq_ignore_ascii_case(name)))
}
