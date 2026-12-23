//! The jobs of this machine, as a table.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::{
    client::{self, talking},
    failure::{Doing, Failure, Result},
    places::Places,
    wire::{self, Listed, Outcome, Phase, Reply, Request},
};

/// How much of a command is shown.
const COMMAND_WIDTH: usize = 60;

pub fn list(places: &Places) -> Result<()> {
    let mut link = client::reach(places)?;
    wire::send(&mut link.output, &Request::List).doing(talking)?;
    let mut jobs =
        wire::receive::<Reply<Vec<Listed>>>(&mut link.input).doing(talking)?.map_err(Failure::Refused)?;
    jobs.sort_by_key(|job| job.summary.asked);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    if jobs.is_empty() {
        println!("no jobs");
    }
    for line in table(&jobs.iter().map(|job| row(job, now)).collect::<Vec<_>>()) {
        println!("{line}");
    }
    Ok(())
}

fn row(job: &Listed, now: u64) -> [String; 5] {
    let stands = match &job.stands {
        Ok(Phase::Waiting) => "waiting".into(),
        Ok(Phase::Preparing) => "preparing".into(),
        Ok(Phase::Running) => "running".into(),
        Err(Outcome::Exited { code }) => format!("exit {code}"),
        Err(Outcome::Stopped) => "stopped".into(),
        Err(Outcome::Failed { .. }) => "failed".into(),
        Err(Outcome::Lost) => "lost".into(),
    };
    let summary = &job.summary;
    let command = summary.command.join(" ").replace('\n', " ");
    let command = match command.char_indices().nth(COMMAND_WIDTH) {
        Some((end, _)) => format!("{}…", &command[..end]),
        None => command,
    };
    [summary.id.clone(), stands, age(now.saturating_sub(summary.asked)), summary.project.clone(), command]
}

fn age(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

fn table<const N: usize>(rows: &[[String; N]]) -> Vec<String> {
    let widths: Vec<usize> =
        (0..N).map(|column| rows.iter().map(|row| row[column].chars().count()).max().unwrap_or(0)).collect();
    rows.iter()
        .map(|row| {
            let cells = row.iter().zip(&widths).map(|(cell, width)| format!("{cell:width$}"));
            cells.collect::<Vec<_>>().join("  ").trim_end().to_owned()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_line_up() {
        let rows = [["a", "running"], ["abc", "x"]].map(|row| row.map(str::to_owned));
        assert_eq!(table(&rows), ["a    running", "abc  x"]);
        assert_eq!([age(59), age(61), age(7300)], ["59s", "1m", "2h"]);
    }
}
