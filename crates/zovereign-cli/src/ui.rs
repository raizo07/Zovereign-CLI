//! Terminal presentation: colours, prompts and in-place progress lines.

use std::io::{self, IsTerminal, Write};
use zovereign_core::Reporter;

pub struct Console {
    color: bool,
    interactive: bool,
    /// A progress line is on screen and must be cleared before normal output.
    open: bool,
    /// `--json` keeps stdout machine-readable; human output moves to stderr.
    to_stderr: bool,
}

impl Console {
    pub fn new(no_color: bool, to_stderr: bool) -> Self {
        let stdout_tty = io::stdout().is_terminal();
        let color = !no_color && stdout_tty && std::env::var_os("NO_COLOR").is_none();
        Self {
            color,
            interactive: stdout_tty && io::stdin().is_terminal(),
            open: false,
            to_stderr,
        }
    }

    pub fn is_tty(&self) -> bool {
        self.interactive
    }

    fn paint(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub fn bold(&self, text: &str) -> String {
        self.paint("1", text)
    }

    pub fn dim(&self, text: &str) -> String {
        self.paint("2", text)
    }

    fn clear(&mut self) {
        if self.open {
            let mut out = self.stream();
            let _ = write!(out, "\r{:<78}\r", "");
            let _ = out.flush();
            self.open = false;
        }
    }

    fn stream(&self) -> Box<dyn Write> {
        if self.to_stderr {
            Box::new(io::stderr())
        } else {
            Box::new(io::stdout())
        }
    }

    fn emit(&mut self, text: &str) {
        self.clear();
        let mut out = self.stream();
        let _ = writeln!(out, "{text}");
        let _ = out.flush();
    }

    pub fn banner(&mut self) {
        let title = format!("zovereign {}", env!("CARGO_PKG_VERSION"));
        let rule = "\u{2500}".repeat(title.len() + 4);
        let dim = self.dim(&format!("\u{256d}{rule}\u{256e}"));
        self.emit(&dim);
        self.emit(&format!(
            "{}{}  {}{}",
            self.dim("\u{2502}"),
            "  ",
            self.bold(&title),
            self.dim("  \u{2502}")
        ));
        self.emit(&self.dim(&format!("\u{2570}{rule}\u{256f}")));
        self.emit(&self.dim("your own Zcash node and lightwalletd, kept healthy"));
    }

    /// Ask a question. Never invents an answer in a pipeline.
    fn ask(&mut self, prompt: &str) -> Option<String> {
        self.clear();
        if self.to_stderr {
            eprint!("{prompt}");
            let _ = io::stderr().flush();
        } else {
            print!("{prompt}");
            let _ = io::stdout().flush();
        }
        let mut line = String::new();
        match io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim().to_string()),
        }
    }
}

impl Reporter for Console {
    fn line(&mut self, message: &str) {
        self.emit(message);
    }

    fn step(&mut self, number: u32, total: u32, title: &str) {
        self.emit("");
        let tag = self.paint("36", &format!("[{number}/{total}]"));
        let heading = self.bold(title);
        self.emit(&format!("{tag} {heading}"));
    }

    fn ok(&mut self, message: &str) {
        let mark = self.paint("32", "\u{2713}");
        self.emit(&format!("  {mark} {message}"));
    }

    fn warn(&mut self, message: &str) {
        let mark = self.paint("33", "!");
        self.emit(&format!("  {mark} {message}"));
    }

    fn fail(&mut self, message: &str) {
        let mark = self.paint("31", "\u{2717}");
        self.emit(&format!("  {mark} {message}"));
    }

    fn info(&mut self, message: &str) {
        for (index, line) in message.lines().enumerate() {
            let gutter = if index == 0 { "\u{2502} " } else { "  " };
            let gutter = self.dim(gutter);
            self.emit(&format!("  {gutter}{line}"));
        }
    }

    fn field(&mut self, label: &str, value: &str) {
        self.emit(&format!("  {} {value}", self.dim(&format!("{label:<11}"))));
    }

    fn progress(&mut self, text: &str) {
        if !self.interactive {
            return;
        }
        let clipped: String = text.chars().take(78).collect();
        let mut out = self.stream();
        let _ = write!(out, "\r{clipped:<78}");
        let _ = out.flush();
        self.open = true;
    }

    fn interactive(&self) -> bool {
        self.interactive
    }

    fn confirm(&mut self, question: &str, default: bool, assume_yes: bool) -> bool {
        if assume_yes {
            return true;
        }
        if !self.interactive {
            return false;
        }
        let suffix = if default { "[Y/n]" } else { "[y/N]" };
        match self.ask(&format!("{question} {suffix} ")) {
            None => false,
            Some(answer) => {
                let answer = answer.to_ascii_lowercase();
                if answer.is_empty() {
                    default
                } else {
                    matches!(answer.as_str(), "y" | "yes")
                }
            }
        }
    }

    fn confirm_typed(&mut self, question: &str, word: &str, assume_yes: bool) -> bool {
        if assume_yes {
            return true;
        }
        if !self.interactive {
            return false;
        }
        self.emit(question);
        match self.ask(&format!("Type {word} to continue: ")) {
            Some(answer) => answer == word,
            None => false,
        }
    }
}

/// Render a status report for a person.
pub fn render_status(report: &zovereign_core::StatusReport, console: &mut Console) {
    use zovereign_core::format;
    let Some(container) = &report.container else {
        return;
    };

    let state = if container.running {
        console.paint("32", "running")
    } else {
        console.paint("31", &container.status)
    };
    let health_colour = match container.health.as_str() {
        "healthy" => "32",
        "starting" => "33",
        _ => "31",
    };
    let health = console.paint(health_colour, &format!("health: {}", container.health));
    console.field("container", &format!("{state}  ({health})"));
    console.field("image", &container.image);
    if container.restarts > 0 {
        console.field("restarts", &container.restarts.to_string());
    }
    if let Some(started) = &container.started_at {
        console.field(
            "started",
            &started
                .chars()
                .take(19)
                .collect::<String>()
                .replace('T', " "),
        );
    }

    if let Some(progress) = &report.progress {
        let detail = progress.message.clone().unwrap_or_default();
        let phase = progress.phase.clone().unwrap_or_else(|| "unknown".into());
        console.field("phase", &format!("{phase}  {}", console.dim(&detail)));
        if let Some(fraction) = progress.fraction() {
            let mut line = format!(
                "{} {:3}%  {} / {}",
                format::bar(fraction, 24),
                (fraction * 100.0) as u64,
                format::bytes(progress.completed_bytes.unwrap_or(0)),
                format::bytes(progress.total_bytes.unwrap_or(0)),
            );
            if let Some(rate) = progress.bytes_per_second {
                line.push_str(&format!("  {}/s", format::bytes(rate)));
            }
            if let Some(eta) = progress.eta_seconds {
                line.push_str(&format!("  ETA {}", format::duration(eta)));
            }
            console.field("progress", &line);
        }
        if let Some(height) = progress.node_height.or(progress.compact_block_height) {
            console.field(
                "height",
                &format!(
                    "{height} of estimated {}",
                    progress.estimated_height.unwrap_or(height)
                ),
            );
        }
    }

    for kind in ["zakura", "lightwalletd"] {
        let state = report.components.get(kind);
        let mark = match state {
            Some(state) if state.valid => console.paint("32", "\u{2713} restored"),
            Some(state) if state.marker => console.paint("31", "\u{2717} incomplete"),
            Some(state) if state.present => console.paint("33", "! present, no marker"),
            _ => console.dim("not downloaded"),
        };
        console.field(kind, &mark);
    }

    if let Some(size) = report.volume_bytes {
        console.field("data", &format!("volume {}", format::bytes(size)));
    }

    if let Some(finding) = report
        .findings
        .iter()
        .find(|finding| finding.level != zovereign_core::Level::Ok)
    {
        console.line("");
        console.warn(&finding.title);
        console.info("Run `zovereign repair` to fix this safely.");
    }
    console.line("");
}
