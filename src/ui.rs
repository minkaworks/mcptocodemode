//! Terminal output: colors that turn off without a TTY or with NO_COLOR, and
//! the cliclack prompts the interactive commands use.

use std::io::IsTerminal;

fn use_color() -> bool {
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() && std::env::var("FORCE_COLOR").ok().as_deref() != Some("0")
}

fn paint(code: u8, text: &str) -> String {
    if use_color() { format!("\u{1b}[{code}m{text}\u{1b}[0m") } else { text.to_string() }
}

pub fn bold(text: &str) -> String {
    paint(1, text)
}
pub fn dim(text: &str) -> String {
    paint(2, text)
}
pub fn green(text: &str) -> String {
    paint(32, text)
}
pub fn cyan(text: &str) -> String {
    paint(36, text)
}
pub fn red(text: &str) -> String {
    paint(31, text)
}
pub fn inverse(text: &str) -> String {
    paint(7, text)
}

/// One choice in a picker.
pub struct Choice {
    pub value: String,
    pub label: String,
    pub hint: String,
}

/// Pick any number of choices. `None` when cancelled.
pub fn choose_many(message: &str, choices: &[Choice], initial: &[String], required: bool) -> Option<Vec<String>> {
    let mut prompt = cliclack::multiselect(message).required(required).initial_values(initial.to_vec());
    for choice in choices {
        prompt = prompt.item(choice.value.clone(), &choice.label, &choice.hint);
    }
    prompt.interact().ok()
}

/// Ask yes or no. `None` when cancelled.
pub fn confirm(message: &str) -> Option<bool> {
    cliclack::confirm(message).interact().ok()
}

pub fn intro(title: &str) {
    let _ = cliclack::intro(title);
}
pub fn outro(message: &str) {
    let _ = cliclack::outro(message);
}
pub fn cancel(message: &str) {
    let _ = cliclack::outro_cancel(message);
}
pub fn note(title: &str, message: &str) {
    let _ = cliclack::note(title, message);
}
pub fn info(message: &str) {
    let _ = cliclack::log::info(message);
}
pub fn warn(message: &str) {
    let _ = cliclack::log::warning(message);
}
pub fn success(message: &str) {
    let _ = cliclack::log::success(message);
}
pub fn error(message: &str) {
    let _ = cliclack::log::error(message);
}

/// A spinner while something runs.
pub struct Spinner(cliclack::ProgressBar);

impl Spinner {
    pub fn start(message: &str) -> Self {
        let spinner = cliclack::spinner();
        spinner.start(message);
        Spinner(spinner)
    }
    pub fn message(&self, message: &str) {
        self.0.set_message(message);
    }
    pub fn stop(&self, message: &str) {
        self.0.stop(message);
    }
    pub fn error(&self, message: &str) {
        self.0.error(message);
    }
}
