//! Tasks, XP and gamification, ported from `src/shared/tasks/gamification.ts`
//! and the deterministic half of `src/main/services/taskEvaluator.ts`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum TaskTier {
    Trivial,
    Easy,
    Medium,
    Hard,
    Epic,
}

impl TaskTier {
    pub const ALL: [TaskTier; 5] = [
        TaskTier::Trivial,
        TaskTier::Easy,
        TaskTier::Medium,
        TaskTier::Hard,
        TaskTier::Epic,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TaskTier::Trivial => "TRIVIAL",
            TaskTier::Easy => "EASY",
            TaskTier::Medium => "MEDIUM",
            TaskTier::Hard => "HARD",
            TaskTier::Epic => "EPIC",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TaskTier::Trivial => "Trivial",
            TaskTier::Easy => "Easy",
            TaskTier::Medium => "Medium",
            TaskTier::Hard => "Hard",
            TaskTier::Epic => "Epic",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_uppercase().as_str() {
            "TRIVIAL" => Some(TaskTier::Trivial),
            "EASY" => Some(TaskTier::Easy),
            "MEDIUM" => Some(TaskTier::Medium),
            "HARD" => Some(TaskTier::Hard),
            "EPIC" => Some(TaskTier::Epic),
            _ => None,
        }
    }

    pub fn range(self) -> (u32, u32) {
        match self {
            TaskTier::Trivial => (15, 30),
            TaskTier::Easy => (35, 70),
            TaskTier::Medium => (75, 150),
            TaskTier::Hard => (160, 300),
            TaskTier::Epic => (320, 500),
        }
    }

    pub fn base_minutes(self) -> u32 {
        match self {
            TaskTier::Trivial => 5,
            TaskTier::Easy => 20,
            TaskTier::Medium => 45,
            TaskTier::Hard => 90,
            TaskTier::Epic => 240,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskCategory {
    Dev,
    DevOps,
    SysAdmin,
    Writing,
    Design,
    Admin,
    Personal,
    Health,
    General,
}

impl TaskCategory {
    pub const ALL: [TaskCategory; 9] = [
        TaskCategory::Dev,
        TaskCategory::DevOps,
        TaskCategory::SysAdmin,
        TaskCategory::Writing,
        TaskCategory::Design,
        TaskCategory::Admin,
        TaskCategory::Personal,
        TaskCategory::Health,
        TaskCategory::General,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TaskCategory::Dev => "Dev",
            TaskCategory::DevOps => "DevOps",
            TaskCategory::SysAdmin => "SysAdmin",
            TaskCategory::Writing => "Writing",
            TaskCategory::Design => "Design",
            TaskCategory::Admin => "Admin",
            TaskCategory::Personal => "Personal",
            TaskCategory::Health => "Health",
            TaskCategory::General => "General",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let lower = value.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|category| category.as_str().to_ascii_lowercase() == lower)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskActionType {
    TerminalCommand,
    CodeRefactor,
    QuickAction,
    DeepWork,
    Communication,
    Maintenance,
}

impl TaskActionType {
    pub const ALL: [TaskActionType; 6] = [
        TaskActionType::TerminalCommand,
        TaskActionType::CodeRefactor,
        TaskActionType::QuickAction,
        TaskActionType::DeepWork,
        TaskActionType::Communication,
        TaskActionType::Maintenance,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TaskActionType::TerminalCommand => "terminal_command",
            TaskActionType::CodeRefactor => "code_refactor",
            TaskActionType::QuickAction => "quick_action",
            TaskActionType::DeepWork => "deep_work",
            TaskActionType::Communication => "communication",
            TaskActionType::Maintenance => "maintenance",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let lower = value.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|action| action.as_str() == lower)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskEvaluation {
    pub tier: TaskTier,
    pub xp_reward: u32,
    pub estimated_minutes: u32,
    pub category_tag: TaskCategory,
    pub action_type: TaskActionType,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GamificationState {
    pub current_level: u32,
    pub current_xp: u32,
    pub total_lifetime_xp: u64,
    pub streak_days: u32,
    pub last_active_date: Option<String>,
}

impl Default for GamificationState {
    fn default() -> Self {
        Self {
            current_level: 1,
            current_xp: 0,
            total_lifetime_xp: 0,
            streak_days: 0,
            last_active_date: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub title: String,
    pub done: bool,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluating: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<TaskTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xp_reward: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_tag: Option<TaskCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_type: Option<TaskActionType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

/// Cumulative lifetime XP required to reach `level`.
pub fn get_xp_for_level(level: u32) -> u64 {
    if level == 0 {
        return 0;
    }
    (100.0 * (level as f64).powf(1.45)).floor() as u64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LevelProgress {
    pub level: u32,
    pub current_xp: u64,
    pub xp_to_next: u64,
    pub xp_for_current_level: u64,
}

pub fn calculate_level_from_total_xp(total_xp: u64) -> LevelProgress {
    let mut level = 1u32;
    while get_xp_for_level(level + 1) <= total_xp {
        level += 1;
        if level > 100_000 {
            break;
        }
    }
    let xp_for_current_level = get_xp_for_level(level);
    let xp_to_next = get_xp_for_level(level + 1) - xp_for_current_level;
    LevelProgress {
        level,
        current_xp: total_xp.saturating_sub(xp_for_current_level),
        xp_to_next,
        xp_for_current_level,
    }
}

/// Streak bonus: +2% per day, capped at +20%.
pub fn apply_streak_bonus(base_xp: u64, streak_days: u64) -> u64 {
    let ratio = (streak_days as f64 * 0.02).min(0.2);
    (base_xp as f64 * (1.0 + ratio)).round() as u64
}

pub fn get_rank_title(level: u32) -> &'static str {
    match level.max(1) {
        40.. => "Grandmaster",
        30..=39 => "Master",
        22..=29 => "Veteran",
        16..=21 => "Adept",
        11..=15 => "Journeyman",
        7..=10 => "Apprentice",
        3..=6 => "Initiate",
        _ => "Novice",
    }
}

/// Local calendar date (`YYYY-MM-DD`) for streak tracking.
pub fn local_date(timestamp_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_millis_opt(timestamp_ms) {
        chrono::LocalResult::Single(date) => date.format("%Y-%m-%d").to_string(),
        _ => String::new(),
    }
}

/// Applies one active day to the state. `today` is a local `YYYY-MM-DD` string.
/// Returns whether the streak advanced.
pub fn register_active_day(state: &mut GamificationState, today: &str) -> bool {
    if state.last_active_date.as_deref() == Some(today) {
        return false;
    }
    let consecutive = state
        .last_active_date
        .as_deref()
        .and_then(|previous| next_day(previous).map(|next| next == today))
        .unwrap_or(false);
    if state.last_active_date.is_none() {
        state.streak_days = 1;
    } else if consecutive {
        state.streak_days = state.streak_days.saturating_add(1);
    } else {
        state.streak_days = 1;
    }
    state.last_active_date = Some(today.to_string());
    true
}

fn next_day(date: &str) -> Option<String> {
    let parsed = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    Some(parsed.succ_opt()?.format("%Y-%m-%d").to_string())
}

const EPIC_HINTS: [&str; 11] = [
    "architecture",
    "migrate",
    "migration",
    "rewrite",
    "rebuild",
    "redesign",
    "launch",
    "platform",
    "infrastructure",
    "from scratch",
    "end-to-end",
];
const HARD_HINTS: [&str; 15] = [
    "implement",
    "refactor",
    "debug",
    "troubleshoot",
    "optimize",
    "security",
    "integration",
    "automate",
    "pipeline",
    "deploy",
    "build",
    "develop",
    "setup",
    "configure",
    "design",
];
const EASY_HINTS: [&str; 16] = [
    "review",
    "update",
    "organize",
    "plan",
    "schedule",
    "write",
    "draft",
    "respond",
    "reply",
    "backup",
    "clean",
    "fix",
    "research",
    "investigate",
    "test",
    "check",
];

fn contains_any(lower: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| lower.contains(needle))
}

fn heuristic_tier(title: &str, word_count: usize) -> TaskTier {
    let lower = title.to_lowercase();
    if contains_any(&lower, &EPIC_HINTS) || word_count >= 8 {
        TaskTier::Epic
    } else if contains_any(&lower, &HARD_HINTS) {
        TaskTier::Hard
    } else if contains_any(&lower, &EASY_HINTS) {
        TaskTier::Easy
    } else if word_count >= 4 {
        TaskTier::Medium
    } else {
        TaskTier::Trivial
    }
}

fn heuristic_category(lower: &str) -> TaskCategory {
    const RULES: [(&[&str], TaskCategory); 8] = [
        (
            &["docker", "kubernetes", "k8s", "terraform", "ci", "cd", "pipeline", "deploy", "infra", "jenkins", "ansible"],
            TaskCategory::DevOps,
        ),
        (
            &["server", "ssh", "backup", "disk", "cpu", "memory", "ram", "network", "firewall", "permission", "system", "database", "vpn", "dns"],
            TaskCategory::SysAdmin,
        ),
        (
            &["code", "bug", "fix", "feature", "api", "function", "debug", "refactor", "test", "git", "commit", "branch", "typescript", "javascript", "python", "react", "programming"],
            TaskCategory::Dev,
        ),
        (
            &["write", "draft", "blog", "email", "document", "report", "essay", "article", "notes", "proposal"],
            TaskCategory::Writing,
        ),
        (
            &["design", "ui", "ux", "mockup", "logo", "wireframe", "figma", "css", "style", "brand", "poster", "graphic"],
            TaskCategory::Design,
        ),
        (
            &["workout", "exercise", "run", "gym", "meditate", "doctor", "water", "sleep", "diet", "walk", "yoga", "stretch"],
            TaskCategory::Health,
        ),
        (
            &["schedule", "meeting", "book", "invoice", "budget", "filing", "calendar", "appointment", "paperwork", "tax", "expense"],
            TaskCategory::Admin,
        ),
        (
            &["errand", "shopping", "buy", "call", "home", "clean", "laundry", "groceries", "gift", "parents", "family"],
            TaskCategory::Personal,
        ),
    ];
    for (needles, category) in RULES {
        if contains_any(lower, needles) {
            return category;
        }
    }
    TaskCategory::General
}

fn heuristic_action(lower: &str) -> TaskActionType {
    if contains_any(
        lower,
        &["ssh", "terminal", "command", "run", "execute", "install", "deploy", "script", "cli", "shell"],
    ) {
        return TaskActionType::TerminalCommand;
    }
    if contains_any(lower, &["refactor", "optimize", "rewrite", "clean up", "improve"]) {
        return TaskActionType::CodeRefactor;
    }
    if contains_any(
        lower,
        &["implement", "build", "develop", "architecture", "migrate", "design", "research", "study", "learn", "plan", "write"],
    ) {
        return TaskActionType::DeepWork;
    }
    if contains_any(
        lower,
        &["email", "message", "call", "meeting", "reply", "respond", "schedule", "follow up"],
    ) {
        return TaskActionType::Communication;
    }
    if contains_any(lower, &["backup", "update", "clean", "organize", "maintain", "housekeeping"]) {
        return TaskActionType::Maintenance;
    }
    TaskActionType::QuickAction
}

/// Deterministic local evaluation used before (and when) the model call fails.
pub fn heuristic_evaluation(title: &str) -> TaskEvaluation {
    let word_count = title.split_whitespace().count();
    let lower = title.to_lowercase();
    let tier = heuristic_tier(title, word_count);
    let (min, max) = tier.range();
    let length_factor = ((word_count.saturating_sub(1)) as f64 / 9.0).clamp(0.0, 1.0);
    let xp_reward = (min as f64 + (max - min) as f64 * length_factor).round() as u32;
    let estimated_minutes =
        (tier.base_minutes() as i64 + word_count as i64).clamp(1, 480) as u32;
    TaskEvaluation {
        tier,
        xp_reward,
        estimated_minutes,
        category_tag: heuristic_category(&lower),
        action_type: heuristic_action(&lower),
        rationale: "local heuristic estimate".into(),
    }
}

/// Normalizes a model response into an evaluation. Accepts a bare object or the
/// first `{...}` block; invalid fields fall back exactly like the TypeScript
/// normalizer.
pub fn parse_model_evaluation(raw: &str) -> Option<TaskEvaluation> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end <= start {
        return None;
    }
    let value: Value = serde_json::from_str(&raw[start..=end]).ok()?;
    let obj = value.as_object()?;
    let field = |snake: &str, camel: &str| obj.get(snake).or_else(|| obj.get(camel));
    let tier = obj
        .get("tier")
        .and_then(Value::as_str)
        .and_then(TaskTier::parse)
        .unwrap_or(TaskTier::Medium);
    let (min, max) = tier.range();
    let xp_reward = match field("xp_reward", "xpReward") {
        Some(Value::Number(number)) => number
            .as_f64()
            .map(|value| value.round() as i64)
            .unwrap_or(min as i64)
            .clamp(min as i64, max as i64) as u32,
        Some(Value::String(text)) => text
            .parse::<f64>()
            .map(|value| value.round() as i64)
            .unwrap_or(min as i64)
            .clamp(min as i64, max as i64) as u32,
        _ => min,
    };
    let estimated_minutes = match field("estimated_minutes", "estimatedMinutes") {
        Some(Value::Number(number)) => number
            .as_f64()
            .map(|value| value.round() as i64)
            .unwrap_or(tier.base_minutes() as i64)
            .clamp(1, 480) as u32,
        Some(Value::String(text)) => text
            .parse::<f64>()
            .map(|value| value.round() as i64)
            .unwrap_or(tier.base_minutes() as i64)
            .clamp(1, 480) as u32,
        _ => tier.base_minutes(),
    };
    let category_tag = field("category_tag", "categoryTag")
        .and_then(Value::as_str)
        .and_then(TaskCategory::parse)
        .unwrap_or(TaskCategory::General);
    let action_type = field("action_type", "actionType")
        .and_then(Value::as_str)
        .and_then(TaskActionType::parse)
        .unwrap_or(TaskActionType::QuickAction);
    let rationale = field("rationale", "rationale")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(120).collect::<String>())
        .unwrap_or_else(|| "evaluated by model".into());

    Some(TaskEvaluation {
        tier,
        xp_reward,
        estimated_minutes,
        category_tag,
        action_type,
        rationale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xp_curve_and_levels() {
        assert_eq!(get_xp_for_level(0), 0);
        assert_eq!(get_xp_for_level(1), 100);
        assert_eq!(get_xp_for_level(2), 273);
        let progress = calculate_level_from_total_xp(0);
        assert_eq!(progress.level, 1);
        assert_eq!(progress.current_xp, 0);
        assert_eq!(progress.xp_to_next, get_xp_for_level(2) - 100);

        let progress = calculate_level_from_total_xp(get_xp_for_level(5));
        assert_eq!(progress.level, 5);
        assert_eq!(progress.current_xp, 0);
    }

    #[test]
    fn streak_bonus_caps_at_twenty_percent() {
        assert_eq!(apply_streak_bonus(100, 0), 100);
        assert_eq!(apply_streak_bonus(100, 5), 110);
        assert_eq!(apply_streak_bonus(100, 50), 120);
        assert_eq!(apply_streak_bonus(0, 12), 0);
    }

    #[test]
    fn rank_titles_match_thresholds() {
        assert_eq!(get_rank_title(0), "Novice");
        assert_eq!(get_rank_title(2), "Novice");
        assert_eq!(get_rank_title(3), "Initiate");
        assert_eq!(get_rank_title(7), "Apprentice");
        assert_eq!(get_rank_title(11), "Journeyman");
        assert_eq!(get_rank_title(16), "Adept");
        assert_eq!(get_rank_title(22), "Veteran");
        assert_eq!(get_rank_title(30), "Master");
        assert_eq!(get_rank_title(40), "Grandmaster");
    }

    #[test]
    fn heuristic_tiers_and_rewards() {
        let trivial = heuristic_evaluation("Buy milk");
        assert_eq!(trivial.tier, TaskTier::Trivial);
        assert_eq!(trivial.xp_reward, 17);
        assert_eq!(trivial.estimated_minutes, 7);
        assert_eq!(trivial.category_tag, TaskCategory::Personal);

        let epic = heuristic_evaluation("Rewrite the entire sync architecture");
        assert_eq!(epic.tier, TaskTier::Epic);
        assert!(epic.xp_reward > 320);

        let hard = heuristic_evaluation("Refactor the parser");
        assert_eq!(hard.tier, TaskTier::Hard);
        assert_eq!(hard.category_tag, TaskCategory::Dev);
        assert_eq!(hard.action_type, TaskActionType::CodeRefactor);

        let easy = heuristic_evaluation("Reply to Anna");
        assert_eq!(easy.tier, TaskTier::Easy);
        assert_eq!(easy.action_type, TaskActionType::Communication);
    }

    #[test]
    fn heuristic_categories() {
        assert_eq!(
            heuristic_evaluation("deploy the kubernetes cluster").category_tag,
            TaskCategory::DevOps
        );
        assert_eq!(
            heuristic_evaluation("rotate the vpn keys on the server").category_tag,
            TaskCategory::SysAdmin
        );
        assert_eq!(
            heuristic_evaluation("draft the launch blog post").category_tag,
            TaskCategory::Writing
        );
        assert_eq!(
            heuristic_evaluation("book the dentist appointment").category_tag,
            TaskCategory::Admin
        );
        assert_eq!(
            heuristic_evaluation("pay the invoice").category_tag,
            TaskCategory::Admin
        );
    }

    #[test]
    fn model_evaluation_normalization() {
        let evaluation = parse_model_evaluation(
            r#"```json
            {"tier":"epic","xpReward":9999,"estimatedMinutes":-4,
             "categoryTag":"devops","actionType":"deep_work","rationale":"  big migration  "}
            ```"#,
        )
        .unwrap();
        assert_eq!(evaluation.tier, TaskTier::Epic);
        assert_eq!(evaluation.xp_reward, 500);
        assert_eq!(evaluation.estimated_minutes, 1);
        assert_eq!(evaluation.category_tag, TaskCategory::DevOps);
        assert_eq!(evaluation.action_type, TaskActionType::DeepWork);
        assert_eq!(evaluation.rationale, "big migration");

        let fallback = parse_model_evaluation(r#"{"tier":"nonsense"}"#).unwrap();
        assert_eq!(fallback.tier, TaskTier::Medium);
        assert_eq!(fallback.xp_reward, 75);
        assert_eq!(fallback.rationale, "evaluated by model");
        assert!(parse_model_evaluation("not json").is_none());
    }

    #[test]
    fn streak_registration() {
        let mut state = GamificationState::default();
        assert!(register_active_day(&mut state, "2026-01-01"));
        assert_eq!(state.streak_days, 1);
        assert!(!register_active_day(&mut state, "2026-01-01"));
        assert!(register_active_day(&mut state, "2026-01-02"));
        assert_eq!(state.streak_days, 2);
        assert!(register_active_day(&mut state, "2026-01-05"));
        assert_eq!(state.streak_days, 1);
        assert!(register_active_day(&mut state, "2026-01-06"));
        assert_eq!(state.streak_days, 2);
    }
}
