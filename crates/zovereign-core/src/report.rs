//! The boundary between decisions and the terminal.
//!
//! `zovereign-core` never prints. It asks a [`Reporter`] to present progress and
//! to confirm destructive steps, which keeps the library usable from a desktop
//! application and the decision table testable.

/// Presentation and confirmation callbacks used by [`crate::Manager`].
pub trait Reporter {
    fn line(&mut self, message: &str);
    fn step(&mut self, number: u32, total: u32, title: &str);
    fn ok(&mut self, message: &str);
    fn warn(&mut self, message: &str);
    fn fail(&mut self, message: &str);
    fn info(&mut self, message: &str);
    fn field(&mut self, label: &str, value: &str);
    /// A transient line, rewritten in place on a terminal.
    fn progress(&mut self, text: &str);

    /// Whether the user is watching a terminal; drives live versus logged output.
    fn interactive(&self) -> bool {
        false
    }

    /// Ask a yes/no question. `assume_yes` short-circuits to `true`.
    fn confirm(&mut self, question: &str, default: bool, assume_yes: bool) -> bool;

    /// Ask the user to type a word, for irreversible steps.
    fn confirm_typed(&mut self, question: &str, word: &str, assume_yes: bool) -> bool;
}

/// A reporter that says nothing and never confirms anything on its own.
///
/// Tests pass `assume_yes` to exercise a flow, so a silent run cannot
/// accidentally perform a destructive step.
#[derive(Default)]
pub struct Silent {
    pub messages: Vec<String>,
}

impl Reporter for Silent {
    fn line(&mut self, message: &str) {
        self.messages.push(message.to_string());
    }
    fn step(&mut self, number: u32, total: u32, title: &str) {
        self.messages.push(format!("[{number}/{total}] {title}"));
    }
    fn ok(&mut self, message: &str) {
        self.messages.push(format!("ok {message}"));
    }
    fn warn(&mut self, message: &str) {
        self.messages.push(format!("warn {message}"));
    }
    fn fail(&mut self, message: &str) {
        self.messages.push(format!("fail {message}"));
    }
    fn info(&mut self, message: &str) {
        self.messages.push(message.to_string());
    }
    fn field(&mut self, label: &str, value: &str) {
        self.messages.push(format!("{label}: {value}"));
    }
    fn progress(&mut self, _text: &str) {}
    fn confirm(&mut self, _question: &str, _default: bool, assume_yes: bool) -> bool {
        assume_yes
    }
    fn confirm_typed(&mut self, _question: &str, _word: &str, assume_yes: bool) -> bool {
        assume_yes
    }
}

/// Print the results of the capability checks.
pub fn render_checks(reporter: &mut dyn Reporter, checks: &[crate::model::Check]) {
    for check in checks {
        match check.level {
            crate::model::Level::Ok => reporter.ok(&format!("{:<14} {}", check.name, check.detail)),
            crate::model::Level::Warn => {
                reporter.warn(&format!("{:<14} {}", check.name, check.detail))
            }
            crate::model::Level::Fail => {
                reporter.fail(&format!("{:<14} {}", check.name, check.detail))
            }
        }
        if check.level != crate::model::Level::Ok && !check.hint.is_empty() {
            reporter.info(&format!("\u{2192} {}", check.hint));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Check;

    #[test]
    fn silent_never_confirms_destructive_steps_by_itself() {
        let mut silent = Silent::default();
        assert!(!silent.confirm("delete?", false, false));
        assert!(!silent.confirm_typed("delete?", "zovereign-data", false));
        assert!(silent.confirm("continue?", true, true));
    }

    #[test]
    fn checks_render_their_names() {
        let mut silent = Silent::default();
        render_checks(&mut silent, &[Check::ok("docker", "Docker 29 running")]);
        assert!(silent
            .messages
            .iter()
            .any(|m| m.contains("docker") && m.contains("Docker 29")));
    }
}
