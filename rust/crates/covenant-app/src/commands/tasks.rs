//! `ipc/store.ts` task handlers (`add-task`, `toggle-task`, `delete-task`,
//! `clear-completed-tasks`, `get-gamification`) and `task-evaluate`.
//!
//! The heuristic evaluation is pure and always available
//! ([`covenant_core::tasks::evaluate_task_heuristically`]); the model
//! refinement (`task-evaluate` with an API key) lands with the live backend —
//! see the TODO in [`Dispatcher::evaluate_task`].

use std::sync::Arc;

use covenant_core::protocol::{TasksCommand, TasksEvent, UiError};
use covenant_core::tasks::{
    apply_completion, apply_task_evaluation, evaluate_task_heuristically, recompute_gamification,
    today_local_date, yesterday_local_date, Task, TaskEvaluation,
};
use uuid::Uuid;

use crate::commands::Dispatcher;

impl Dispatcher {
    pub(crate) async fn tasks(&self, command: TasksCommand) {
        match command {
            TasksCommand::List | TasksCommand::GetGamification => self.emit_tasks().await,
            TasksCommand::Add { title } => self.add_task(title).await,
            TasksCommand::Toggle { id, done } => {
                self.mutate_tasks("toggle task", move |tasks| {
                    if let Some(task) = tasks.iter_mut().find(|task| task.id == id) {
                        task.done = done;
                    }
                })
                .await;
            }
            TasksCommand::Delete(id) => {
                self.mutate_tasks("delete task", move |tasks| {
                    tasks.retain(|task| task.id != id);
                })
                .await;
            }
            TasksCommand::ClearCompleted => self.clear_completed().await,
            TasksCommand::Evaluate(id) => self.evaluate_task(id).await,
            TasksCommand::ApplyEvaluation(evaluation) => {
                self.apply_evaluation(*evaluation).await;
            }
        }
    }

    async fn emit_tasks(&self) {
        let domain = Arc::clone(&self.services.domain);
        match self
            .blocking("read tasks", move || {
                let tasks = domain.tasks()?;
                let gamification = domain.gamification()?;
                Ok((tasks, gamification))
            })
            .await
        {
            Ok((tasks, gamification)) => {
                self.ui.tasks(TasksEvent::Updated {
                    tasks,
                    gamification: recompute_gamification(&gamification),
                });
            }
            Err(error) => self.ui.error(error),
        }
    }

    async fn add_task(&self, title: String) {
        let title = title.trim().to_string();
        if title.is_empty() {
            self.ui
                .error(UiError::new("INVALID_TASK", "A task needs a title."));
            return;
        }
        let domain = Arc::clone(&self.services.domain);
        let now = covenant_store::now_ms();
        let result = self
            .blocking("add task", move || {
                let mut tasks = domain.tasks()?;
                let evaluation = evaluate_task_heuristically(&title);
                let task = apply_task_evaluation(
                    Task {
                        id: Uuid::new_v4().to_string(),
                        title,
                        done: false,
                        created_at: now,
                        evaluating: Some(false),
                        tier: None,
                        xp_reward: None,
                        estimated_minutes: None,
                        category_tag: None,
                        action_type: None,
                        rationale: None,
                    },
                    &evaluation,
                );
                tasks.push(task);
                domain.set_tasks(tasks.clone())?;
                let gamification = domain.gamification()?;
                Ok((tasks, gamification))
            })
            .await;
        match result {
            Ok((tasks, gamification)) => {
                self.ui.tasks(TasksEvent::Updated {
                    tasks,
                    gamification: recompute_gamification(&gamification),
                });
                // TODO(live-ai): refine the heuristic with the model and emit
                // `TasksEvent::Evaluating(id)` in between, like `add-task` in
                // the Electron main process. The offline build keeps the
                // heuristic tier and never leaves `evaluating:true`.
            }
            Err(error) => self.ui.error(error),
        }
    }

    async fn mutate_tasks<F>(&self, what: &'static str, change: F)
    where
        F: FnOnce(&mut Vec<Task>) + Send + 'static,
    {
        let domain = Arc::clone(&self.services.domain);
        let result = self
            .blocking(what, move || {
                let mut tasks = domain.tasks()?;
                change(&mut tasks);
                domain.set_tasks(tasks.clone())?;
                let gamification = domain.gamification()?;
                Ok((tasks, gamification))
            })
            .await;
        match result {
            Ok((tasks, gamification)) => {
                self.ui.tasks(TasksEvent::Updated {
                    tasks,
                    gamification: recompute_gamification(&gamification),
                });
            }
            Err(error) => self.ui.error(error),
        }
    }

    async fn clear_completed(&self) {
        let domain = Arc::clone(&self.services.domain);
        let result = self
            .blocking("clear completed tasks", move || {
                let tasks = domain.tasks()?;
                let gamification = domain.gamification()?;
                let result = apply_completion(
                    &tasks,
                    &gamification,
                    &today_local_date(),
                    &yesterday_local_date(),
                );
                domain.set_tasks(result.tasks.clone())?;
                domain.set_gamification(result.gamification.clone())?;
                Ok(result)
            })
            .await;
        match result {
            Ok(result) => {
                self.ui.tasks(TasksEvent::Updated {
                    tasks: result.tasks.clone(),
                    gamification: result.gamification.clone(),
                });
                self.ui.tasks(TasksEvent::Completed(Box::new(result)));
            }
            Err(error) => self.ui.error(error),
        }
    }

    async fn evaluate_task(&self, id: String) {
        let domain = Arc::clone(&self.services.domain);
        let result = self
            .blocking("evaluate task", move || {
                let mut tasks = domain.tasks()?;
                let Some(index) = tasks.iter().position(|task| task.id == id) else {
                    return Ok(None);
                };
                let evaluation = evaluate_task_heuristically(&tasks[index].title);
                tasks[index] = apply_task_evaluation(tasks[index].clone(), &evaluation);
                domain.set_tasks(tasks.clone())?;
                let gamification = domain.gamification()?;
                Ok(Some((tasks, gamification)))
            })
            .await;
        match result {
            Ok(Some((tasks, gamification))) => {
                self.ui.tasks(TasksEvent::Updated {
                    tasks,
                    gamification: recompute_gamification(&gamification),
                });
            }
            Ok(None) => self
                .ui
                .error(UiError::new("TASK_NOT_FOUND", "Unknown task id.")),
            Err(error) => self.ui.error(error),
        }
    }

    async fn apply_evaluation(&self, evaluation: TaskEvaluation) {
        let domain = Arc::clone(&self.services.domain);
        let result = self
            .blocking("apply task evaluation", move || {
                let mut tasks = domain.tasks()?;
                // The protocol carries no task id with the evaluation: apply it
                // to the most recent task still marked `evaluating`, else to the
                // most recent task, like the renderer's async refinement.
                let index = tasks
                    .iter()
                    .rposition(|task| task.evaluating == Some(true))
                    .or_else(|| tasks.len().checked_sub(1));
                let Some(index) = index else {
                    return Ok(None);
                };
                tasks[index] = apply_task_evaluation(tasks[index].clone(), &evaluation);
                tasks[index].evaluating = Some(false);
                domain.set_tasks(tasks.clone())?;
                let gamification = domain.gamification()?;
                Ok(Some((tasks, gamification)))
            })
            .await;
        match result {
            Ok(Some((tasks, gamification))) => {
                self.ui.tasks(TasksEvent::Updated {
                    tasks,
                    gamification: recompute_gamification(&gamification),
                });
            }
            Ok(None) => self.ui.error(UiError::new(
                "TASK_NOT_FOUND",
                "No task is waiting for an evaluation.",
            )),
            Err(error) => self.ui.error(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_support::{temp_root, Harness};
    use covenant_core::protocol::{AppCommand, AppEvent};
    use covenant_core::tasks::GamificationState;

    fn harness(name: &str) -> Harness {
        Harness::new(temp_root(name), crate::chat_backend::default_backend())
    }

    fn updated(events: &[AppEvent]) -> Option<(Vec<Task>, GamificationState)> {
        events.iter().find_map(|event| match event {
            AppEvent::Tasks(TasksEvent::Updated {
                tasks,
                gamification,
            }) => Some((tasks.clone(), gamification.clone())),
            _ => None,
        })
    }

    #[tokio::test]
    async fn adding_a_task_stores_a_heuristic_evaluation() {
        let mut harness = harness("tasks-add");
        harness
            .run(AppCommand::Tasks(TasksCommand::Add {
                title: "  Write the parity report  ".into(),
            }))
            .await;
        let (tasks, _) = updated(&harness.events()).expect("updated");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].title, "Write the parity report");
        assert!(tasks[0].tier.is_some());
        assert!(tasks[0].xp_reward.unwrap_or(0) > 0);
        assert_eq!(tasks[0].evaluating, Some(false));
    }

    #[tokio::test]
    async fn blank_titles_are_rejected() {
        let mut harness = harness("tasks-blank");
        harness
            .run(AppCommand::Tasks(TasksCommand::Add {
                title: "   ".into(),
            }))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "INVALID_TASK"
        )));
    }

    #[tokio::test]
    async fn toggling_and_deleting_persist() {
        let mut harness = harness("tasks-toggle");
        harness
            .run(AppCommand::Tasks(TasksCommand::Add {
                title: "Ship it".into(),
            }))
            .await;
        let (tasks, _) = updated(&harness.events()).expect("updated");
        let id = tasks[0].id.clone();

        harness
            .run(AppCommand::Tasks(TasksCommand::Toggle {
                id: id.clone(),
                done: true,
            }))
            .await;
        let (tasks, _) = updated(&harness.events()).expect("updated");
        assert!(tasks[0].done);

        harness
            .run(AppCommand::Tasks(TasksCommand::Delete(id)))
            .await;
        let (tasks, _) = updated(&harness.events()).expect("updated");
        assert!(tasks.is_empty());
    }

    #[tokio::test]
    async fn clearing_completed_awards_xp() {
        let mut harness = harness("tasks-clear");
        harness
            .run(AppCommand::Tasks(TasksCommand::Add {
                title: "Ship it".into(),
            }))
            .await;
        let (tasks, _) = updated(&harness.events()).expect("updated");
        let id = tasks[0].id.clone();
        harness
            .run(AppCommand::Tasks(TasksCommand::Toggle { id, done: true }))
            .await;
        harness
            .run(AppCommand::Tasks(TasksCommand::ClearCompleted))
            .await;

        let events = harness.events();
        let completed = events.iter().find_map(|event| match event {
            AppEvent::Tasks(TasksEvent::Completed(result)) => Some(result.clone()),
            _ => None,
        });
        let completed = completed.expect("completed result");
        assert_eq!(completed.cleared_count, 1);
        assert!(completed.xp_gained > 0);
        assert!(completed.tasks.is_empty());
        assert!(completed.gamification.total_lifetime_xp > 0);
    }

    #[tokio::test]
    async fn evaluating_an_unknown_task_reports_not_found() {
        let mut harness = harness("tasks-evaluate");
        harness
            .run(AppCommand::Tasks(TasksCommand::Evaluate("nope".into())))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "TASK_NOT_FOUND"
        )));
    }

    #[tokio::test]
    async fn listing_reads_the_persisted_document() {
        let mut harness = harness("tasks-list");
        harness
            .run(AppCommand::Tasks(TasksCommand::Add {
                title: "Persisted".into(),
            }))
            .await;
        harness.events();
        harness.run(AppCommand::Tasks(TasksCommand::List)).await;
        let (tasks, gamification) = updated(&harness.events()).expect("updated");
        assert_eq!(tasks.len(), 1);
        assert_eq!(gamification.current_level, 1);
    }
}
