//! The jobs, as a table.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::{
    client::Machine,
    failure::Result,
    machines,
    places::Places,
    wire::{Listed, Outcome, Phase},
};

/// How much of a command is shown.
const COMMAND_WIDTH: usize = 60;

pub fn list(places: &Places, on: Option<&str>) -> Result<()> {
    let machines = machines::jobs(places, on)?;
    // Where a job is, only says something when there is more than one place.
    let is_only_here = matches!(machines.as_slice(), [(Machine::Here, _)]);
    let mut jobs: Vec<(&Machine, &Listed)> =
        machines.iter().flat_map(|(machine, jobs)| jobs.iter().map(move |job| (machine, job))).collect();
    jobs.sort_by_key(|(_, job)| job.summary.asked);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    if jobs.is_empty() {
        println!("no jobs");
    }
    let rows: Vec<Vec<String>> = jobs
        .into_iter()
        .map(|(machine, job)| {
            let place = (!is_only_here).then(|| machine.name().to_owned());
            let [id, rest @ ..] = row(job, now);
            [id].into_iter().chain(place).chain(rest).collect()
        })
        .collect();
    table(&rows).iter().for_each(|line| println!("{line}"));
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

/// Columns as wide as what is in them. What is last in its row can be longer.
pub fn table(rows: &[Vec<String>]) -> Vec<String> {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let width_of = |column: usize| {
        let cells = rows.iter().filter(|row| row.len() > column + 1).map(|row| row[column].chars().count());
        cells.max().unwrap_or(0)
    };
    let widths: Vec<usize> = (0..columns).map(width_of).collect();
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
        let rows: [&[&str]; 3] = [&["a", "running", "x"], &["abc", "y", "z"], &["b", "does not answer"]];
        let rows = rows.map(|row| row.iter().map(|cell| (*cell).to_owned()).collect());
        assert_eq!(table(&rows), ["a    running  x", "abc  y        z", "b    does not answer"]);
        assert_eq!([age(59), age(61), age(7300)], ["59s", "1m", "2h"]);
    }
}
