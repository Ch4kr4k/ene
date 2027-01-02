//! `/mode` and `/agents stop`: what [`runtime::execution`] is set to, in words.

use runtime::execution::{self, Mode};

/// Runs `/mode [direct|coordinated|orchestrated|auto|off]`.
pub fn run(args: &str) -> String {
    let name = args.trim();
    if name.is_empty() {
        return report();
    }
    let mode = Mode::parse(name);
    if mode.is_none() && !name.eq_ignore_ascii_case("off") {
        return "usage: /mode [direct|coordinated|orchestrated|auto|off]".to_string();
    }
    let stopped = execution::set_mode(mode);
    let mut lines = vec![report()];
    if !stopped.is_empty() {
        lines.push(format!("  Stopped        {}", stopped.join(", ")));
    }
    lines.join("\n")
}

/// Runs `/agents stop`.
pub fn stop_agents() -> String {
    let stopped = tools::stop_agents("the user stopped it");
    if stopped.is_empty() {
        "No agent is running.".to_string()
    } else {
        format!("Stopped {}.", stopped.join(", "))
    }
}

fn report() -> String {
    let status = execution::status();
    let word = |key: &str| status[key].as_str();
    let mut lines = Vec::new();
    let mut line = |label: &str, value: String| lines.push(format!("  {label:<14} {value}"));
    line(
        "Mode",
        match word("mode") {
            Some(mode) => format!(
                "{mode} (this session; \"execution\": {{\"mode\": …}} in the settings keeps one)"
            ),
            None => "not set: the model starts agents as it sees fit".to_string(),
        },
    );
    if let Some(strategy) = word("strategy") {
        line("In force", strategy.to_string());
    }
    if let (Some(rules), Some(allowed)) = (word("recommended"), word("allowed")) {
        line(
            "Rules advise",
            format!(
                "{rules}; possible now: {allowed} ({})",
                word("reason").unwrap_or("?")
            ),
        );
    }
    if let Some(network) = word("observed_network") {
        line(
            "Network",
            format!(
                "{network}, only observed; agreed with the rules {} of {} times",
                status["network_agreed"], status["network_compared"]
            ),
        );
    }
    if word("mode").is_some() {
        line(
            "Helpers",
            format!(
                "{} running, {} started for this task, {} tokens",
                status["helpers_running"], status["helpers_started"], status["helper_tokens"]
            ),
        );
    }
    lines.join("\n")
}
