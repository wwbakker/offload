//! An image and a setup command, written as the Dockerfile they are short for.

use std::path::Path;

use serde_json::json;

use crate::config::Setup;

/// Where the project is, in an image that does not say.
pub const DEFAULT_WORKDIR: &str = "/work";

/// Only the files setup names are copied before it runs, so only they make it run again.
pub fn generate(image: &str, setup: Option<&Setup>) -> String {
    let copies =
        |files: &[std::path::PathBuf]| -> Vec<String> { files.iter().map(|file| copy(file)).collect() };
    let steps = setup.map_or_else(Vec::new, |setup| {
        let mut steps = copies(&setup.files);
        // As a list, so that a command of several lines is one step.
        steps.push(format!("RUN {}", json!(["/bin/sh", "-ec", setup.run])));
        steps
    });
    [format!("FROM {image}"), format!("WORKDIR {DEFAULT_WORKDIR}")]
        .into_iter()
        .chain(steps)
        .fold(String::new(), |text, line| text + &line + "\n")
}

fn copy(file: &Path) -> String {
    let name = file.to_string_lossy();
    format!("COPY {}", json!([name, name]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_runs_after_its_own_files_only() {
        let setup =
            Setup { run: "npm ci\necho \"done\"".into(), files: vec!["a b.json".into(), "x/y".into()] };
        assert_eq!(
            generate("node:24", Some(&setup)),
            "FROM node:24\nWORKDIR /work\nCOPY [\"a b.json\",\"a b.json\"]\nCOPY [\"x/y\",\"x/y\"]\n\
             RUN [\"/bin/sh\",\"-ec\",\"npm ci\\necho \\\"done\\\"\"]\n"
        );
    }

    #[test]
    fn an_image_alone_still_has_a_place_for_the_project() {
        assert_eq!(generate("alpine", None), "FROM alpine\nWORKDIR /work\n");
    }
}
