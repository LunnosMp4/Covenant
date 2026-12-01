//! Tasks, gamification and task evaluation.
//!
//! Ported from `src/shared/tasks/gamification.ts`, `src/shared/tasks/task.ts`,
//! `src/main/features/tasks.ts` and `src/main/services/taskEvaluator.ts`.
//! The LLM refinement pass lives in the network crate; this module owns the
//! deterministic heuristic, the JSON normalization of a model answer and the
//! XP/level/streak math applied when completed tasks are cleared.

use std::sync::OnceLock;

use chrono::{DateTime, Datelike, Local};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Complexity bucket, with the XP bounds it awards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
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

    /// Invalid or missing tiers fall back to `MEDIUM`, like the model normalizer.
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_uppercase).as_deref() {
            Some("TRIVIAL") => TaskTier::Trivial,
            Some("EASY") => TaskTier::Easy,
            Some("HARD") => TaskTier::Hard,
            Some("EPIC") => TaskTier::Epic,
            _ => TaskTier::Medium,
        }
    }

    /// `TIER_RANGES`: TRIVIAL 15–30, EASY 35–70, MEDIUM 75–150, HARD 160–300,
    /// EPIC 320–500.
    pub const fn range(self) -> TierRange {
        match self {
            TaskTier::Trivial => TierRange { min: 15, max: 30 },
            TaskTier::Easy => TierRange { min: 35, max: 70 },
            TaskTier::Medium => TierRange { min: 75, max: 150 },
            TaskTier::Hard => TierRange { min: 160, max: 300 },
            TaskTier::Epic => TierRange { min: 320, max: 500 },
        }
    }

    /// Inherent duration used when the model omits `estimated_minutes`.
    pub const fn base_minutes(self) -> i64 {
        match self {
            TaskTier::Trivial => 5,
            TaskTier::Easy => 20,
            TaskTier::Medium => 45,
            TaskTier::Hard => 90,
            TaskTier::Epic => 240,
        }
    }
}

/// Inclusive XP bounds for a tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierRange {
    pub min: i64,
    pub max: i64,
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

    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("Dev") => TaskCategory::Dev,
            Some("DevOps") => TaskCategory::DevOps,
            Some("SysAdmin") => TaskCategory::SysAdmin,
            Some("Writing") => TaskCategory::Writing,
            Some("Design") => TaskCategory::Design,
            Some("Admin") => TaskCategory::Admin,
            Some("Personal") => TaskCategory::Personal,
            Some("Health") => TaskCategory::Health,
            _ => TaskCategory::General,
        }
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

    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("terminal_command") => TaskActionType::TerminalCommand,
            Some("code_refactor") => TaskActionType::CodeRefactor,
            Some("deep_work") => TaskActionType::DeepWork,
            Some("communication") => TaskActionType::Communication,
            Some("maintenance") => TaskActionType::Maintenance,
            _ => TaskActionType::QuickAction,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskEvaluation {
    pub tier: TaskTier,
    pub xp_reward: i64,
    pub estimated_minutes: i64,
    pub category_tag: TaskCategory,
    pub action_type: TaskActionType,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GamificationState {
    pub current_level: i64,
    #[serde(rename = "currentXP")]
    pub current_xp: i64,
    #[serde(rename = "totalLifetimeXP")]
    pub total_lifetime_xp: i64,
    pub streak_days: i64,
    /// Local calendar day (`YYYY-MM-DD`) of the last clear, if any.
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

impl GamificationState {
    /// `DEFAULT_GAMIFICATION`.
    pub const fn initial() -> Self {
        Self {
            current_level: 1,
            current_xp: 0,
            total_lifetime_xp: 0,
            streak_days: 0,
            last_active_date: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub xp_reward: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_minutes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_tag: Option<TaskCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_type: Option<TaskActionType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearCompletedResult {
    pub tasks: Vec<Task>,
    pub gamification: GamificationState,
    pub xp_gained: i64,
    pub level_up: bool,
    pub streak_bonus_applied: bool,
    pub cleared_count: usize,
}

/// Level progress reported alongside the persisted gamification state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LevelProgress {
    pub level: i64,
    #[serde(rename = "currentXP")]
    pub current_xp: i64,
    pub xp_to_next: i64,
    pub xp_for_current_level: i64,
}

/// `getXpForLevel`: cumulative lifetime XP needed to reach `level`.
/// `floor(100 * level^1.45)`, and `0` for non-positive levels.
pub fn get_xp_for_level(level: f64) -> i64 {
    if !(level > 0.0) {
        return 0;
    }
    (100.0 * level.powf(1.45)).floor() as i64
}

/// Defensive bound for the level walk. Level 40 (Grandmaster) needs ~21 000 XP,
/// so this is unreachable in real play; it only stops a corrupted store value
/// (e.g. `i64::MAX`) from spinning the loop for hours.
const MAX_LEVEL: i64 = 1_000_000;

/// `calculateLevelFromTotalXp`.
pub fn calculate_level_from_total_xp(total_xp: f64) -> LevelProgress {
    let safe_total = total_xp.max(0.0).floor() as i64;
    let mut level: i64 = 1;
    while level < MAX_LEVEL && get_xp_for_level((level + 1) as f64) <= safe_total {
        level += 1;
    }

    let xp_for_current_level = get_xp_for_level(level as f64);
    let xp_to_next = get_xp_for_level((level + 1) as f64) - xp_for_current_level;
    let current_xp = (safe_total - xp_for_current_level).max(0);

    LevelProgress {
        level,
        current_xp,
        xp_to_next,
        xp_for_current_level,
    }
}

/// `applyStreakBonus`: +2 % per streak day, capped at +20 %.
pub fn apply_streak_bonus(base_xp: i64, streak_days: i64) -> i64 {
    let safe_base = base_xp.max(0);
    let safe_streak = streak_days.max(0);
    let bonus_ratio = (safe_streak as f64 * 0.02).min(0.2);
    (safe_base as f64 * (1.0 + bonus_ratio)).round() as i64
}

/// `getRankTitle`.
pub fn get_rank_title(level: i64) -> &'static str {
    let safe_level = level.max(1);
    match safe_level {
        l if l >= 40 => "Grandmaster",
        l if l >= 30 => "Master",
        l if l >= 22 => "Veteran",
        l if l >= 16 => "Adept",
        l if l >= 11 => "Journeyman",
        l if l >= 7 => "Apprentice",
        l if l >= 3 => "Initiate",
        _ => "Novice",
    }
}

/// `getGamification`: level and current XP are always recomputed from
/// `totalLifetimeXP`, and both counters are floored and clamped at 0.
pub fn recompute_gamification(state: &GamificationState) -> GamificationState {
    let total_lifetime_xp = state.total_lifetime_xp.max(0);
    let progress = calculate_level_from_total_xp(total_lifetime_xp as f64);
    GamificationState {
        current_level: progress.level,
        current_xp: progress.current_xp,
        total_lifetime_xp,
        streak_days: state.streak_days.max(0),
        last_active_date: state
            .last_active_date
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
    }
}

/// Local calendar key (`YYYY-MM-DD`) used for streak bookkeeping.
pub fn local_date_key(date: &DateTime<Local>) -> String {
    format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day())
}

/// Key of the local day before `date` (DST-safe: computed on the naive date).
pub fn previous_local_date_key(date: &DateTime<Local>) -> String {
    let previous = date
        .date_naive()
        .pred_opt()
        .unwrap_or_else(|| date.date_naive());
    format!(
        "{:04}-{:02}-{:02}",
        previous.year(),
        previous.month(),
        previous.day()
    )
}

/// Today's local key. Reads the clock: call it from the app layer only.
pub fn today_local_date() -> String {
    local_date_key(&Local::now())
}

/// Yesterday's local key. Reads the clock: call it from the app layer only.
pub fn yesterday_local_date() -> String {
    previous_local_date_key(&Local::now())
}

fn clamp_f64(value: f64, min: f64, max: f64) -> f64 {
    value.max(min).min(max)
}

// ---------------------------------------------------------------------------
// Heuristic evaluation (`src/main/services/taskEvaluator.ts`)
// ---------------------------------------------------------------------------

const EPIC_PATTERN: &str = r"\b(architecture|migrate|migration|rewrite|rebuild|redesign|launch|platform|infrastructure|from scratch|end-to-end)\b";
const HARD_PATTERN: &str = r"\b(implement|refactor|debug|troubleshoot|optimize|security|integration|automate|pipeline|deploy|build|develop|setup|configure|design)\b";
const EASY_PATTERN: &str = r"\b(review|update|organize|plan|schedule|write|draft|respond|reply|backup|clean|fix|research|investigate|test)\b";

const CATEGORY_PATTERNS: [(&str, TaskCategory); 7] = [
    (
        r"\b(docker|kubernetes|k8s|terraform|ci\b|cd\b|pipeline|deploy|infra|jenkins|ansible)\b",
        TaskCategory::DevOps,
    ),
    (
        r"\b(server|ssh|backup|disk|cpu|memory|ram|network|firewall|permission|system|database|vpn|dns)\b",
        TaskCategory::SysAdmin,
    ),
    (
        r"\b(code|bug|fix|feature|api|function|debug|refactor|test|git|commit|branch|typescript|javascript|python|react|programming)\b",
        TaskCategory::Dev,
    ),
    (
        r"\b(write|draft|blog|email|document|report|essay|article|notes|proposal)\b",
        TaskCategory::Writing,
    ),
    (
        r"\b(design|ui|ux|mockup|logo|wireframe|figma|css|style|brand|poster|graphic)\b",
        TaskCategory::Design,
    ),
    (
        r"\b(workout|exercise|run|gym|meditate|doctor|water|sleep|diet|walk|yoga|stretch)\b",
        TaskCategory::Health,
    ),
    (
        r"\b(schedule|meeting|book|invoice|budget|filing|calendar|appointment|paperwork|tax|expense)\b",
        TaskCategory::Admin,
    ),
];

const PERSONAL_PATTERN: &str =
    r"\b(errand|shopping|buy|call|home|clean|laundry|groceries|gift|parents|family)\b";

const ACTION_PATTERNS: [(&str, TaskActionType); 5] = [
    (
        r"\b(ssh|terminal|command|run|execute|install|deploy|script|cli|shell)\b",
        TaskActionType::TerminalCommand,
    ),
    (
        r"\b(refactor|optimize|rewrite|clean up|improve)\b",
        TaskActionType::CodeRefactor,
    ),
    (
        r"\b(implement|build|develop|architecture|migrate|design|research|study|learn|plan|write)\b",
        TaskActionType::DeepWork,
    ),
    (
        r"\b(email|message|call|meeting|reply|respond|schedule|follow up)\b",
        TaskActionType::Communication,
    ),
    (
        r"\b(backup|update|clean|organize|maintain|housekeeping)\b",
        TaskActionType::Maintenance,
    ),
];

struct HeuristicPatterns {
    epic: Regex,
    hard: Regex,
    easy: Regex,
    categories: Vec<(Regex, TaskCategory)>,
    personal: Regex,
    actions: Vec<(Regex, TaskActionType)>,
}

static PATTERNS: OnceLock<Option<HeuristicPatterns>> = OnceLock::new();

impl HeuristicPatterns {
    fn compile() -> Option<Self> {
        Some(Self {
            epic: Regex::new(EPIC_PATTERN).ok()?,
            hard: Regex::new(HARD_PATTERN).ok()?,
            easy: Regex::new(EASY_PATTERN).ok()?,
            categories: CATEGORY_PATTERNS
                .iter()
                .map(|(pattern, category)| Some((Regex::new(pattern).ok()?, *category)))
                .collect::<Option<Vec<_>>>()?,
            personal: Regex::new(PERSONAL_PATTERN).ok()?,
            actions: ACTION_PATTERNS
                .iter()
                .map(|(pattern, action)| Some((Regex::new(pattern).ok()?, *action)))
                .collect::<Option<Vec<_>>>()?,
        })
    }
}

/// Patterns are literals, so compilation cannot fail in practice. The `Option`
/// keeps the module panic-free: on the impossible failure the classifier falls
/// back to word counts and `General` / `quick_action`.
fn patterns() -> Option<&'static HeuristicPatterns> {
    PATTERNS.get_or_init(HeuristicPatterns::compile).as_ref()
}

/// Deterministic, provider-free task evaluation. Always available and used as
/// the fallback whenever the model refinement fails.
pub fn evaluate_task_heuristically(title: &str) -> TaskEvaluation {
    let text = title.to_lowercase();
    let word_count = text.split_whitespace().count();
    let compiled = patterns();

    let tier = match compiled {
        Some(patterns) if patterns.epic.is_match(&text) || word_count >= 8 => TaskTier::Epic,
        Some(patterns) if patterns.hard.is_match(&text) => TaskTier::Hard,
        Some(patterns) if patterns.easy.is_match(&text) => TaskTier::Easy,
        _ if word_count >= 8 => TaskTier::Epic,
        _ if word_count >= 4 => TaskTier::Medium,
        _ => TaskTier::Trivial,
    };

    let bounds = tier.range();
    // Deterministic, length-scaled reward within the tier's bounds.
    let length_factor = clamp_f64((word_count as f64 - 1.0) / 9.0, 0.0, 1.0);
    let xp_reward =
        ((bounds.min as f64) + (bounds.max - bounds.min) as f64 * length_factor).round() as i64;

    let estimated_minutes = ((tier.base_minutes() + word_count as i64) as f64)
        .round()
        .clamp(1.0, 480.0) as i64;

    let category_tag = compiled
        .and_then(|patterns| {
            patterns
                .categories
                .iter()
                .find(|(pattern, _)| pattern.is_match(&text))
                .map(|(_, category)| *category)
                .or_else(|| {
                    patterns
                        .personal
                        .is_match(&text)
                        .then_some(TaskCategory::Personal)
                })
        })
        .unwrap_or(TaskCategory::General);

    let action_type = compiled
        .and_then(|patterns| {
            patterns
                .actions
                .iter()
                .find(|(pattern, _)| pattern.is_match(&text))
                .map(|(_, action)| *action)
        })
        .unwrap_or(TaskActionType::QuickAction);

    TaskEvaluation {
        tier,
        xp_reward,
        estimated_minutes,
        category_tag,
        action_type,
        rationale: "local heuristic estimate".to_string(),
    }
}

/// `normalizeEvaluation`: repairs the model's JSON before it reaches the store.
///
/// Field names are the snake_case keys requested by the evaluation prompt
/// (`xp_reward`, `estimated_minutes`, `category_tag`, `action_type`).
pub fn normalize_task_evaluation(raw: &Value) -> TaskEvaluation {
    let get = |key: &str| raw.get(key);
    let as_string = |key: &str| get(key).and_then(Value::as_str);

    let tier = TaskTier::parse(as_string("tier"));
    let bounds = tier.range();

    let xp_reward = match get("xp_reward").and_then(Value::as_f64) {
        Some(value) if value.is_finite() => (value.round() as i64).clamp(bounds.min, bounds.max),
        _ => bounds.min,
    };

    let estimated_minutes = match get("estimated_minutes").and_then(Value::as_f64) {
        Some(value) if value.is_finite() => (value.round() as i64).clamp(1, 480),
        _ => tier.base_minutes(),
    };

    let category_tag = TaskCategory::parse(as_string("category_tag"));
    let action_type = TaskActionType::parse(as_string("action_type"));

    let rationale = as_string("rationale")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(120).collect::<String>())
        .unwrap_or_else(|| "evaluated by model".to_string());

    TaskEvaluation {
        tier,
        xp_reward,
        estimated_minutes,
        category_tag,
        action_type,
        rationale,
    }
}

/// `parseEvaluationContent`: accepts a bare JSON object or the first `{…}`
/// block of a padded / fenced answer.
pub fn parse_task_evaluation(content: &str) -> Option<TaskEvaluation> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        return Some(normalize_task_evaluation(&parsed));
    }

    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    let parsed = serde_json::from_str::<Value>(&trimmed[start..=end]).ok()?;
    Some(normalize_task_evaluation(&parsed))
}

/// Applies an evaluation onto a task (the TS object spread in `applyTaskEvaluation`).
pub fn apply_task_evaluation(task: Task, evaluation: &TaskEvaluation) -> Task {
    Task {
        tier: Some(evaluation.tier),
        xp_reward: Some(evaluation.xp_reward),
        estimated_minutes: Some(evaluation.estimated_minutes),
        category_tag: Some(evaluation.category_tag),
        action_type: Some(evaluation.action_type),
        rationale: Some(evaluation.rationale.clone()),
        ..task
    }
}

/// `clearCompletedTasks`, with the clock injected as the two local date keys.
///
/// Removes every completed task, awards the streak-adjusted sum of their XP
/// (falling back to the heuristic when a task has no reward), advances the
/// streak and recomputes the level.
pub fn apply_completion(
    tasks: &[Task],
    gamification: &GamificationState,
    today: &str,
    yesterday: &str,
) -> ClearCompletedResult {
    let remaining: Vec<Task> = tasks.iter().filter(|task| !task.done).cloned().collect();
    let cleared_count = tasks.len() - remaining.len();

    if cleared_count == 0 {
        return ClearCompletedResult {
            tasks: remaining,
            gamification: recompute_gamification(gamification),
            xp_gained: 0,
            level_up: false,
            streak_bonus_applied: false,
            cleared_count: 0,
        };
    }

    let base_xp: i64 = tasks
        .iter()
        .filter(|task| task.done)
        .map(|task| {
            task.xp_reward
                .unwrap_or_else(|| evaluate_task_heuristically(&task.title).xp_reward)
        })
        .sum();

    let state = recompute_gamification(gamification);
    let mut streak_days = state.streak_days;
    let mut streak_bonus_applied = false;
    match state.last_active_date.as_deref() {
        Some(last) if last == today => {
            // Same day — streak unchanged, no bonus flag.
        }
        Some(last) if last == yesterday => {
            streak_days += 1;
            streak_bonus_applied = true;
        }
        _ => {
            streak_days = 1;
            streak_bonus_applied = true;
        }
    }

    let awarded_xp = apply_streak_bonus(base_xp, streak_days);
    let total_lifetime_xp = state.total_lifetime_xp + awarded_xp;
    let progress = calculate_level_from_total_xp(total_lifetime_xp as f64);

    let next_gamification = GamificationState {
        current_level: progress.level,
        current_xp: progress.current_xp,
        total_lifetime_xp,
        streak_days,
        last_active_date: Some(today.to_string()),
    };

    ClearCompletedResult {
        tasks: remaining,
        gamification: next_gamification,
        xp_gained: awarded_xp,
        level_up: progress.level > state.current_level,
        streak_bonus_applied,
        cleared_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task(id: &str, title: &str, done: bool, xp: Option<i64>) -> Task {
        Task {
            id: id.into(),
            title: title.into(),
            done,
            created_at: 0,
            evaluating: None,
            tier: None,
            xp_reward: xp,
            estimated_minutes: None,
            category_tag: None,
            action_type: None,
            rationale: None,
        }
    }

    #[test]
    fn xp_thresholds_match_the_source() {
        assert_eq!(get_xp_for_level(0.0), 0);
        assert_eq!(get_xp_for_level(-3.0), 0);
        assert_eq!(get_xp_for_level(1.0), 100);
        assert_eq!(get_xp_for_level(2.0), 273);
        assert_eq!(get_xp_for_level(3.0), 491);
        let growth = get_xp_for_level(10.0) as f64 / get_xp_for_level(5.0) as f64;
        assert!(growth > 2.0);
    }

    #[test]
    fn level_progress_matches_the_source() {
        let zero = calculate_level_from_total_xp(0.0);
        assert_eq!(zero.level, 1);
        assert_eq!(zero.current_xp, 0);
        assert_eq!(zero.xp_to_next, 173);
        assert_eq!(zero.xp_for_current_level, 100);

        let negative = calculate_level_from_total_xp(-50.0);
        assert_eq!(negative.level, 1);
        assert_eq!(negative.current_xp, 0);

        let exact = calculate_level_from_total_xp(273.0);
        assert_eq!(exact.level, 2);
        assert_eq!(exact.current_xp, 0);
        assert_eq!(exact.xp_to_next, 218);

        let partial = calculate_level_from_total_xp(500.0);
        assert_eq!(partial.level, 3);
        assert_eq!(partial.current_xp, 9);
        assert_eq!(partial.xp_to_next, 255);
    }

    #[test]
    fn streak_bonus_caps_at_twenty_percent() {
        assert_eq!(apply_streak_bonus(100, 0), 100);
        assert_eq!(apply_streak_bonus(100, 1), 102);
        assert_eq!(apply_streak_bonus(100, 5), 110);
        assert_eq!(apply_streak_bonus(100, 10), 120);
        assert_eq!(apply_streak_bonus(100, 20), 120);
        assert_eq!(apply_streak_bonus(-10, 5), 0);
        assert_eq!(apply_streak_bonus(100, -1), 100);
    }

    #[test]
    fn rank_titles_follow_level_thresholds() {
        assert_eq!(get_rank_title(1), "Novice");
        assert_eq!(get_rank_title(3), "Initiate");
        assert_eq!(get_rank_title(7), "Apprentice");
        assert_eq!(get_rank_title(11), "Journeyman");
        assert_eq!(get_rank_title(16), "Adept");
        assert_eq!(get_rank_title(22), "Veteran");
        assert_eq!(get_rank_title(30), "Master");
        assert_eq!(get_rank_title(40), "Grandmaster");
        assert_eq!(get_rank_title(0), "Novice");
        assert_eq!(get_rank_title(-5), "Novice");
    }

    #[test]
    fn heuristics_classify_like_the_source() {
        let bug = evaluate_task_heuristically("Fix login bug");
        assert_eq!(bug.tier, TaskTier::Easy);
        assert_eq!(bug.category_tag, TaskCategory::Dev);
        assert_eq!(bug.action_type, TaskActionType::QuickAction);
        assert!((35..=70).contains(&bug.xp_reward));

        let refactor = evaluate_task_heuristically("Refactor authentication module");
        assert_eq!(refactor.tier, TaskTier::Hard);
        assert_eq!(refactor.category_tag, TaskCategory::Dev);
        assert_eq!(refactor.action_type, TaskActionType::CodeRefactor);

        let deploy = evaluate_task_heuristically("Deploy Kubernetes cluster to production");
        assert_eq!(deploy.tier, TaskTier::Hard);
        assert_eq!(deploy.category_tag, TaskCategory::DevOps);
        assert_eq!(deploy.action_type, TaskActionType::TerminalCommand);

        let water = evaluate_task_heuristically("Drink more water");
        assert_eq!(water.tier, TaskTier::Trivial);
        assert_eq!(water.category_tag, TaskCategory::Health);
        assert_eq!(water.rationale, "local heuristic estimate");

        let epic = evaluate_task_heuristically(
            "Build a complete end-to-end platform architecture from scratch with migration",
        );
        assert_eq!(epic.tier, TaskTier::Epic);
        assert_eq!(
            evaluate_task_heuristically("a b c d e f g h").tier,
            TaskTier::Epic
        );

        let rewrite = evaluate_task_heuristically("Rewrite database migration");
        assert!((1..=480).contains(&rewrite.estimated_minutes));
    }

    #[test]
    fn heuristics_fall_back_to_general_and_quick_action() {
        let custom = evaluate_task_heuristically("Zebra");
        assert_eq!(custom.category_tag, TaskCategory::General);
        assert_eq!(custom.action_type, TaskActionType::QuickAction);
        assert_eq!(custom.tier, TaskTier::Trivial);
    }

    #[test]
    fn evaluation_normalization_repairs_model_output() {
        let raw = json!({
            "tier": " epic ",
            "xp_reward": 9_999,
            "estimated_minutes": 0,
            "category_tag": "Nope",
            "action_type": "teleport",
            "rationale": "  ships the thing  "
        });
        let normalized = normalize_task_evaluation(&raw);
        assert_eq!(normalized.tier, TaskTier::Epic);
        assert_eq!(normalized.xp_reward, 500);
        assert_eq!(normalized.estimated_minutes, 1);
        assert_eq!(normalized.category_tag, TaskCategory::General);
        assert_eq!(normalized.action_type, TaskActionType::QuickAction);
        assert_eq!(normalized.rationale, "ships the thing");

        let missing = normalize_task_evaluation(&json!({}));
        assert_eq!(missing.tier, TaskTier::Medium);
        assert_eq!(missing.xp_reward, 75);
        assert_eq!(missing.estimated_minutes, 45);
        assert_eq!(missing.rationale, "evaluated by model");

        let non_numeric = normalize_task_evaluation(&json!({
            "tier": "EASY",
            "xp_reward": "lots",
            "estimated_minutes": null
        }));
        assert_eq!(non_numeric.xp_reward, 35);
        assert_eq!(non_numeric.estimated_minutes, 20);
    }

    #[test]
    fn evaluation_parsing_accepts_bare_and_padded_json() {
        let bare = parse_task_evaluation(r#"{"tier":"HARD","xp_reward":200}"#).unwrap();
        assert_eq!(bare.tier, TaskTier::Hard);
        assert_eq!(bare.xp_reward, 200);

        let fenced =
            parse_task_evaluation("```json\n{\"tier\":\"EASY\",\"xp_reward\":40}\n```").unwrap();
        assert_eq!(fenced.tier, TaskTier::Easy);

        assert!(parse_task_evaluation("   ").is_none());
        assert!(parse_task_evaluation("no json here").is_none());
    }

    #[test]
    fn completion_awards_xp_and_advances_the_streak() {
        let tasks = vec![
            task("a", "Fix login bug", true, Some(40)),
            task("b", "Write notes", true, None),
            task("c", "Ship it", false, Some(999)),
        ];
        let state = GamificationState {
            streak_days: 2,
            total_lifetime_xp: 200,
            last_active_date: Some("2026-11-30".into()),
            ..GamificationState::initial()
        };

        let result = apply_completion(&tasks, &state, "2026-12-01", "2026-11-30");
        assert_eq!(result.cleared_count, 2);
        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.tasks[0].id, "c");
        assert!(result.streak_bonus_applied);
        assert_eq!(result.gamification.streak_days, 3);

        let heuristic_xp = evaluate_task_heuristically("Write notes").xp_reward;
        assert_eq!(result.xp_gained, apply_streak_bonus(40 + heuristic_xp, 3));
        assert_eq!(
            result.gamification.total_lifetime_xp,
            200 + result.xp_gained
        );
        assert_eq!(
            result.gamification.current_level,
            calculate_level_from_total_xp(result.gamification.total_lifetime_xp as f64).level
        );
        assert_eq!(
            result.gamification.last_active_date.as_deref(),
            Some("2026-12-01")
        );
    }

    #[test]
    fn completion_on_the_same_day_keeps_the_streak() {
        let tasks = vec![task("a", "Fix login bug", true, Some(100))];
        let state = GamificationState {
            streak_days: 6,
            total_lifetime_xp: 273,
            last_active_date: Some("2026-12-01".into()),
            ..GamificationState::initial()
        };
        let result = apply_completion(&tasks, &state, "2026-12-01", "2026-11-30");
        assert!(!result.streak_bonus_applied);
        assert_eq!(result.gamification.streak_days, 6);
        assert_eq!(result.xp_gained, 112);
        assert!(!result.level_up);
    }

    #[test]
    fn completion_resets_a_broken_streak_and_reports_level_up() {
        let tasks = vec![task("a", "Fix login bug", true, Some(500))];
        let state = GamificationState {
            current_level: 1,
            streak_days: 9,
            total_lifetime_xp: 320,
            last_active_date: Some("2026-10-01".into()),
            ..GamificationState::initial()
        };
        let result = apply_completion(&tasks, &state, "2026-12-01", "2026-11-30");
        assert!(result.streak_bonus_applied);
        assert_eq!(result.gamification.streak_days, 1);
        assert_eq!(result.xp_gained, 510);
        assert!(result.level_up);
        assert_eq!(result.gamification.current_level, 4);
    }

    #[test]
    fn completion_without_done_tasks_is_a_no_op() {
        let tasks = vec![task("a", "Fix login bug", false, Some(40))];
        let state = GamificationState {
            total_lifetime_xp: 273,
            streak_days: 4,
            ..GamificationState::initial()
        };
        let result = apply_completion(&tasks, &state, "2026-12-01", "2026-11-30");
        assert_eq!(result.cleared_count, 0);
        assert_eq!(result.xp_gained, 0);
        assert!(!result.level_up);
        assert!(!result.streak_bonus_applied);
        assert_eq!(result.tasks.len(), 1);
        // The stored level is ignored: it is recomputed from lifetime XP.
        assert_eq!(result.gamification.current_level, 2);
        assert_eq!(result.gamification.current_xp, 0);
    }

    #[test]
    fn gamification_is_recomputed_from_lifetime_xp() {
        let state = GamificationState {
            current_level: 99,
            current_xp: 99,
            total_lifetime_xp: 273,
            streak_days: -3,
            last_active_date: Some("  ".into()),
        };
        let normalized = recompute_gamification(&state);
        assert_eq!(normalized.current_level, 2);
        assert_eq!(normalized.current_xp, 0);
        assert_eq!(normalized.streak_days, 0);
        assert_eq!(normalized.last_active_date, None);
    }

    #[test]
    fn date_keys_use_the_local_calendar() {
        use chrono::TimeZone;
        let date = Local.with_ymd_and_hms(2026, 12, 1, 9, 30, 0).unwrap();
        assert_eq!(local_date_key(&date), "2026-12-01");
        assert_eq!(previous_local_date_key(&date), "2026-11-30");

        let march_first = Local.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).unwrap();
        assert_eq!(previous_local_date_key(&march_first), "2026-02-28");
    }

    #[test]
    fn task_json_uses_camel_case_keys() {
        let value = serde_json::to_value(TaskEvaluation {
            tier: TaskTier::Hard,
            xp_reward: 200,
            estimated_minutes: 90,
            category_tag: TaskCategory::DevOps,
            action_type: TaskActionType::TerminalCommand,
            rationale: "x".into(),
        })
        .unwrap();
        assert_eq!(value["xpReward"], 200);
        assert_eq!(value["estimatedMinutes"], 90);
        assert_eq!(value["categoryTag"], "DevOps");
        assert_eq!(value["actionType"], "terminal_command");
        assert_eq!(value["tier"], "HARD");

        let state = serde_json::to_value(GamificationState::initial()).unwrap();
        assert_eq!(state["currentLevel"], 1);
        assert_eq!(state["currentXP"], 0);
        assert_eq!(state["totalLifetimeXP"], 0);
        assert_eq!(state["lastActiveDate"], serde_json::Value::Null);
    }
}
