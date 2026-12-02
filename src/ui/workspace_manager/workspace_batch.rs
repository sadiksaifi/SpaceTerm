use std::collections::BTreeMap;

use gpui::{SharedString, accesskit, px};
use spaceterm_core::hierarchy::{CloseTarget as CoreCloseTarget, Outcome, RetainedOutcome};
use spaceterm_ui::{Dialog, DialogCloseDecision, DialogInitialFocus, DialogOutcome};

use super::*;
use crate::terminal::workspace_client::WorkspaceSnapshot;
use crate::ui::workspaces::{
    OutcomeOwner, WorkspaceCloseApproval, WorkspaceCloseState, WorkspaceCloseUnavailable,
    WorkspaceEditNotifications, WorkspaceEditSource, WorkspaceRefusalReason, Workspaces,
};

pub(super) enum BatchKillState {
    Idle,
    Confirming,
    Running,
}

struct ReviewedWorkspace {
    local: WorkspaceId,
    machine: MachineKey,
    target: CoreCloseTarget,
    label: String,
    approval: WorkspaceCloseApproval,
}

enum KillResult {
    Killed,
    Refused(&'static str),
    Unconfirmed,
}

struct BatchResult {
    label: String,
    result: KillResult,
    answer: Option<OutcomeOwner>,
}

struct PendingKill {
    edits: WorkspaceEditSource,
    updates: WorkspaceEditNotifications,
    answer: OutcomeOwner,
    completion: async_channel::Receiver<Result<RetainedOutcome, WorkspaceRefusalReason>>,
}

struct BatchWorkspaceList(Vec<SharedString>);

impl Render for BatchWorkspaceList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = crate::ui::appearance::chrome(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(self.0.iter().enumerate().map(|(index, line)| {
                div()
                    .id(("batch-workspace", index))
                    .role(accesskit::Role::Label)
                    .aria_value(line.clone())
                    .chrome_text(appearance.typography.style(TextRole::Body))
                    .whitespace_normal()
                    .child(line.clone())
            }))
    }
}

impl WorkspaceManager {
    pub(super) const fn batch_kill_running(&self) -> bool {
        matches!(self.batch_kill, BatchKillState::Running)
    }

    pub(super) fn show_batch_kill_in_progress(window: &mut Window, cx: &mut Context<Self>) {
        Self::show_unavailable_with_title(
            "Kill Workspaces in Progress",
            "Wait for the current request to finish, then try again.",
            window,
            cx,
        );
    }

    pub(super) fn detach_workspaces(
        &mut self,
        mut workspaces: Vec<WorkspaceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if workspaces.iter().any(|id| {
            !self
                .binding
                .owning(*id)
                .is_some_and(Workspaces::attachments_changeable)
        }) {
            Self::show_unavailable_with_title(
                "Couldn’t Detach Workspaces",
                "A selected Workspace is unavailable for Detach. Check the selection and try again.",
                window,
                cx,
            );
            return;
        }
        // Choose the replacement Active Workspace only after the other selected rows are gone.
        let active = self.workspaces.active_workspace_id();
        workspaces.sort_by_key(|id| Some(*id) == active);
        for id in workspaces {
            self.detach_workspace(id, window, cx);
        }
    }

    pub(super) fn request_batch_kill(
        &mut self,
        workspaces: Vec<WorkspaceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if workspaces.len() < 2 || self.has_pending_close_confirmation() {
            return;
        }
        if self.batch_kill_running() {
            Self::show_batch_kill_in_progress(window, cx);
            return;
        }
        let reviewed = workspaces
            .into_iter()
            .map(|id| self.review_batch_workspace(id, cx))
            .collect::<Result<Vec<_>, _>>();
        let reviewed = match reviewed {
            Ok(reviewed) => reviewed,
            Err(message) => {
                Self::show_unavailable_with_title("Couldn’t Kill Workspaces", &message, window, cx);
                return;
            }
        };
        let Some(handle) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let count = reviewed.len();
        let title = format!("Kill {count} Workspaces?");
        let list = reviewed
            .iter()
            .map(|item| SharedString::from(item.label.clone()))
            .collect();
        let dialog = Dialog::new(
            ModalId::new("kill-workspaces-confirmation"),
            title.clone(),
            title,
            vec![
                ModalAction::new(
                    CloseConfirmationAction::Confirm,
                    format!("Kill {count} Workspaces"),
                    ModalActionRole::Affirmative,
                    CLOSE_CONFIRM_SELECTOR,
                ).with_intent(ModalActionIntent::Destructive)
                 .with_emphasis(ModalActionEmphasis::Prominent),
                ModalAction::new(
                    CloseConfirmationAction::Cancel,
                    "Cancel",
                    ModalActionRole::Cancel,
                    CLOSE_CANCEL_SELECTOR,
                ),
            ],
            DialogInitialFocus::Action(CloseConfirmationAction::Cancel),
        ).description("This ends their Terminal Sessions and permanently removes their saved organization for every client. Repository files and Worktrees stay on disk.")
         .body(cx.new(|_| BatchWorkspaceList(list)));
        let presented = self.with_sidebar_rename_held(
            window,
            cx,
            move |outcome, cx| {
                let _ = handle.update(cx, |manager, window, cx| {
                    if matches!(
                        outcome,
                        DialogOutcome::Completed {
                            action_id: CloseConfirmationAction::Confirm,
                            ..
                        }
                    ) {
                        manager.submit_batch_kill(reviewed, window, cx);
                    } else {
                        manager.finish_batch_kill(window, cx);
                    }
                });
            },
            |window, cx, on_result| {
                dialog.present(window, cx, |_, _, _| DialogCloseDecision::Allow, on_result)
            },
        );
        if presented.is_ok() {
            self.batch_kill = BatchKillState::Confirming;
        }
    }

    fn review_batch_workspace(
        &self,
        local: WorkspaceId,
        cx: &App,
    ) -> Result<ReviewedWorkspace, String> {
        let missing = || {
            "A selected Workspace is no longer available. Check the selection and try again."
                .to_owned()
        };
        let machine = self.binding.owner(local).ok_or_else(missing)?;
        let binding = self.binding.get(machine).ok_or_else(missing)?;
        let facts = binding.facts(local).ok_or_else(missing)?;
        let name = self
            .binding
            .origin(machine)
            .and_then(MachineOrigin::remote_name);
        let machine_name = name.as_deref().unwrap_or(
            crate::desktop_profile::DesktopPresentation::get(cx)
                .wording()
                .this_computer,
        );
        let label = format!("“{}” ({machine_name})", facts.name);
        let target = CoreCloseTarget::KillWorkspace {
            workspace: facts.core,
        };
        if let Some(reason) = binding.batch_kill_blocker(facts) {
            return Err(format!("{label}: {reason}"));
        }
        let approval = binding.close_approval(target).map_err(|reason| {
            let message = match reason {
                WorkspaceCloseUnavailable::Edits(reason) => reason.explanation(),
                WorkspaceCloseUnavailable::Missing => "This Workspace is no longer available.",
                WorkspaceCloseUnavailable::Unreported => {
                    "Wait for SpaceTerm to check its Terminal Sessions, then try again."
                }
            };
            format!("{label}: {message}")
        })?;
        Ok(ReviewedWorkspace {
            local,
            machine,
            target,
            label,
            approval,
        })
    }

    fn check_batch_workspace(
        &self,
        item: &ReviewedWorkspace,
        snapshot: Option<&WorkspaceSnapshot>,
        cx: &App,
    ) -> Result<(), &'static str> {
        if self.binding.owner(item.local) != Some(item.machine)
            || self.close_target(CloseTarget::KillWorkspace(item.local), cx) != Some(item.target)
        {
            return Err("The Workspace is no longer in the sidebar.");
        }
        let snapshot = snapshot.ok_or("The Machine is no longer available.")?;
        if !snapshot.connected {
            return Err(WorkspaceRefusalReason::Offline.explanation());
        }
        let binding = self
            .binding
            .get(item.machine)
            .ok_or("The Machine is no longer available.")?;
        let facts = binding
            .facts(item.local)
            .ok_or("The Workspace is no longer in the sidebar.")?;
        if let Some(reason) = binding.batch_kill_blocker(facts) {
            return Err(reason);
        }
        match item.approval.state_in(snapshot.inventory.as_ref()) {
            WorkspaceCloseState::Current => Ok(()),
            WorkspaceCloseState::Missing => Err("The Workspace is no longer available."),
            WorkspaceCloseState::Changed => {
                Err("Its Panes or Terminal Sessions changed. Review the Workspace again.")
            }
        }
    }

    fn batch_kill_snapshot(&self, machine: MachineKey) -> Option<WorkspaceSnapshot> {
        Some(self.binding.get(machine)?.edits().transport().snapshot())
    }

    fn submit_batch_kill(
        &mut self,
        reviewed: Vec<ReviewedWorkspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Read each transport before dispatching any part of the batch. Its latest publication
        // can be ahead of the inventory the window has applied.
        let mut snapshots = BTreeMap::new();
        if let Some((item, reason)) = reviewed.iter().find_map(|item| {
            let snapshot = snapshots
                .entry(item.machine)
                .or_insert_with(|| self.batch_kill_snapshot(item.machine));
            self.check_batch_workspace(item, snapshot.as_ref(), cx)
                .err()
                .map(|reason| (item, reason))
        }) {
            self.batch_kill = BatchKillState::Idle;
            Self::show_unavailable_with_title(
                "Couldn’t Kill Workspaces",
                &format!("{}: {reason} No requests were sent.", item.label),
                window,
                cx,
            );
            return;
        }
        let Some(handle) = window.window_handle().downcast::<Self>() else {
            self.finish_batch_kill(window, cx);
            return;
        };
        self.batch_kill = BatchKillState::Running;
        let mut machines = BTreeMap::<_, Vec<_>>::new();
        for (order, item) in reviewed.into_iter().enumerate() {
            machines
                .entry(item.machine)
                .or_default()
                .push((order, item));
        }
        // One request at a time per Machine works within its bounded edit queue. Independent
        // Machines can make progress while another waits for an answer.
        let tasks: Vec<_> = machines
            .into_values()
            .map(|items| {
                cx.spawn(async move |_, cx| {
                    let mut results = Vec::with_capacity(items.len());
                    let mut interrupted = false;
                    for (order, item) in items {
                        let label = item.label.clone();
                        let (result, answer) = if interrupted {
                            (
                                KillResult::Refused(
                                    "The Machine disconnected before the request was sent.",
                                ),
                                None,
                            )
                        } else {
                            let pending = handle.update(cx, |manager, window, cx| {
                                manager.submit_batch_workspace(item, window, cx)
                            });
                            match pending {
                                Ok(Ok(pending)) => pending.wait().await,
                                Ok(Err(reason)) => (KillResult::Refused(reason), None),
                                Err(_) => break,
                            }
                        };
                        interrupted |= matches!(result, KillResult::Unconfirmed);
                        results.push((
                            order,
                            BatchResult {
                                label,
                                result,
                                answer,
                            },
                        ));
                    }
                    results
                })
            })
            .collect();
        cx.spawn(async move |_, cx| {
            let mut results = Vec::new();
            for task in tasks {
                results.extend(task.await);
            }
            results.sort_by_key(|(order, _)| *order);
            let _ = handle.update(cx, |manager, window, cx| {
                manager.present_batch_results(
                    results.into_iter().map(|(_, result)| result).collect(),
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    fn submit_batch_workspace(
        &mut self,
        item: ReviewedWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<PendingKill, &'static str> {
        self.check_batch_workspace(&item, self.batch_kill_snapshot(item.machine).as_ref(), cx)?;
        let held_keyboard = self.close_target_is_active(CloseTarget::KillWorkspace(item.local), cx)
            && self.content_holds_keyboard(window, cx);
        let binding = self
            .binding
            .get_mut(item.machine)
            .ok_or("The Machine is no longer available.")?;
        let edits = binding.edits();
        let updates = binding.subscribe();
        let answer = edits.owner();
        let completion = binding
            .close_for_batch(item.approval, answer.ticket())
            .map_err(batch_refusal)?;
        self.prepare_close_keyboard(CloseTarget::KillWorkspace(item.local), held_keyboard, cx);
        self.sync_workspaces(item.machine, window, cx);
        Ok(PendingKill {
            edits,
            updates,
            answer,
            completion,
        })
    }

    fn present_batch_results(
        &mut self,
        results: Vec<BatchResult>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if results
            .iter()
            .all(|item| matches!(item.result, KillResult::Killed))
        {
            self.finish_batch_kill(window, cx);
            return;
        }
        let rows = results.iter().map(|item| {
            let status = match item.result {
                KillResult::Killed => "Killed.",
                KillResult::Refused(reason) => reason,
                KillResult::Unconfirmed => "SpaceTerm couldn’t confirm the outcome. Check this Workspace when the Machine reconnects.",
            };
            SharedString::from(format!("{}: {status}", item.label))
        }).collect();
        let owners: Vec<_> = results
            .into_iter()
            .filter_map(|item| item.answer)
            .map(OutcomeOwner::lifecycle)
            .collect();
        let Some(handle) = window.window_handle().downcast::<Self>() else {
            self.finish_batch_kill(window, cx);
            return;
        };
        let dialog = Dialog::new(
            ModalId::new("kill-workspaces-result"),
            "Kill Workspaces Result",
            "Kill Workspaces Result",
            vec![ModalAction::new(
                (),
                "OK",
                ModalActionRole::Cancel,
                CLOSE_DISMISS_SELECTOR,
            )],
            DialogInitialFocus::Action(()),
        )
        .description("Some requests were refused or could not be confirmed.")
        .body(cx.new(|_| BatchWorkspaceList(rows)));
        let result = self.with_sidebar_rename_held(
            window,
            cx,
            move |_, cx| {
                let _ = handle.update(cx, |manager, window, cx| {
                    manager.finish_batch_kill(window, cx)
                });
            },
            |window, cx, on_result| {
                dialog.present_with_lifecycle(
                    window,
                    cx,
                    |_, _, _| DialogCloseDecision::Allow,
                    on_result,
                    move |event, cx| {
                        for owner in &owners {
                            owner(event, cx);
                        }
                    },
                )
            },
        );
        if result.is_err() {
            self.finish_batch_kill(window, cx);
        }
    }

    fn finish_batch_kill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.batch_kill = BatchKillState::Idle;
        self.close_empty_workspace_window(window, cx);
        cx.notify();
    }
}

impl PendingKill {
    async fn wait(self) -> (KillResult, Option<OutcomeOwner>) {
        let result = loop {
            let snapshot = self.edits.snapshot();
            if let Ok(answer) = self.completion.try_recv() {
                break kill_result(answer);
            }
            if !snapshot.connected {
                break KillResult::Unconfirmed;
            }
            let next = futures_lite::future::race(
                async {
                    Some(
                        self.completion
                            .recv()
                            .await
                            .map_or(KillResult::Unconfirmed, kill_result),
                    )
                },
                async {
                    self.updates
                        .recv()
                        .await
                        .err()
                        .map(|_| KillResult::Unconfirmed)
                },
            )
            .await;
            if let Some(result) = next {
                break result;
            }
        };
        let owner = match result {
            KillResult::Killed => {
                self.answer.presented();
                None
            }
            KillResult::Refused(_) => Some(self.answer),
            KillResult::Unconfirmed => None,
        };
        (result, owner)
    }
}

fn kill_result(answer: Result<RetainedOutcome, WorkspaceRefusalReason>) -> KillResult {
    match answer {
        Ok(answer) => match answer.outcome {
            Outcome::Accepted { .. } => KillResult::Killed,
            Outcome::StaleConfirmation => KillResult::Refused(
                "Its Panes or Terminal Sessions changed. Review the Workspace again.",
            ),
            Outcome::Missing => KillResult::Refused("The Workspace is no longer available."),
            _ => KillResult::Refused("SpaceTerm Core refused the request."),
        },
        Err(reason) => KillResult::Refused(batch_refusal(reason)),
    }
}

fn batch_refusal(reason: WorkspaceRefusalReason) -> &'static str {
    match reason {
        WorkspaceRefusalReason::Value => "SpaceTerm couldn’t submit the request.",
        _ => reason.explanation(),
    }
}
