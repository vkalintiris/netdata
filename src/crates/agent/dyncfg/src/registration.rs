// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon knows of a registration of the restore protocol (`restore-v1`, `src/plugins.d/DYNCFG.md`).
//!
//! A job of a collector waits until the daemon tells it, in one message, which settings to use and whether it is
//! enabled: the *decision*. The daemon must know at each moment what it asked and what came back, because a job must
//! not run twice, or with settings that the user replaced.
//!
//! ```text
//! config <id> restore <generation> <revision> <policy> <selection> [<child>]      a decision
//! config <id> <command> [<name>] restore-v1 <generation> <revision>               an edit, or a policy
//! ```
//!
//! Three things have numbers. A [`Binding`] is one registration: a new one voids all that was asked of the old one. A
//! [`Revision`] is one decision or edit: the plugin takes the highest. A [`DeliveryId`] is one message: a decision that
//! is repeated keeps its revision, and only the answer to the last message counts.
//!
//! What happens to a job, by its [`Stage`]. An empty cell: it cannot happen, or it changes nothing. The exact table, with
//! what is sent and answered, is `tests/table.txt`; a test compares it with the code.
//!
//! | | `Adding` | `Pending` | `Uncertain` | `Adopted` | `Blocked` | `Removed` |
//! |---|---|---|---|---|---|---|
//! | `create .. template`, the parent's | offered if saved, else gone | offered if saved | offered if saved | offered if saved | offered if saved | offered if saved |
//! | `create .. request`, not saved | | new decision | new decision | new decision | new decision | |
//! | `create .. added` | published; decision once the Add is saved | | | | | |
//! | `create .. publish` | published | published | published | published | published | a new registration, `Adopted` |
//! | `delete .. unlist` | | hidden | hidden | hidden | hidden | |
//! | `delete` | gone if published | gone, or `Withdrawn` if saved | the same | the same, or `Removed` during a Remove | the same | |
//! | 202, 298 to a decision | | `Adopted` | | | | |
//! | 422 to a decision | | `Blocked` | | | | |
//! | another answer, or none | | `Uncertain` | | | | |
//! | the deadline | shown as incomplete | `Uncertain` | | `Uncertain` if not published | the same | |
//! | the template's policy | | new decision | new decision | sent | new decision | |
//! | the user's Disable | refused | new decision | new decision | sent | sent | refused |
//! | the user's Update, Remove | refused | refused | refused, decision repeated | sent | sent, and an Update that is accepted makes it `Adopted` | only Remove, which removes the file |
//! | the user's Enable, Restart | refused | refused | refused, decision repeated | sent | refused | refused |

use std::fmt;
use std::time::Instant;

use crate::node::Action;

/// One registration of a configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Binding(pub u64);

/// Orders the decisions and the edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Revision(pub u64);

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// One message, whose answer counts while no later one was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeliveryId(pub u64);

/// How the owner of a configuration and the daemon speak about it.
#[derive(Clone, Debug, Default)]
pub(crate) enum Protocol {
    /// Without the restore protocol, or without an owner.
    #[default]
    Plain,
    /// The plugin took its registration back, or its template was registered anew. What the user saved waits for the
    /// next one.
    Withdrawn,
    Restore(Registration),
}

/// Who can be asked about a configuration, and whether users see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    /// Nobody: a job that a user adds and the plugin has not published, or one that the plugin has removed.
    Private,
    /// Its template: a saved job that was offered to the plugin and that it has not published.
    ViaTemplate,
    /// Itself: the plugin has published it.
    Published,
    /// Itself, but the plugin took it off the list while it tries to start it. Only the policy of the template
    /// reaches it, and a new job of its name may replace it.
    Hidden,
}

/// Where the settings of a registration stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// A user adds it. It is passive until the Add is accepted and saved, and then gets its decision.
    Adding,
    /// The decision was sent.
    Pending,
    /// The decision has no answer, or a strange one: the plugin may have done it. The next command of a user repeats it.
    Uncertain,
    /// The plugin has the settings.
    Adopted,
    /// The plugin refused the saved settings, or they are damaged. The user has to replace or remove them.
    Blocked,
    /// The plugin has carried out a Remove, whose answer is not here yet or was lost.
    Removed,
}

/// A command of a user on its way.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Edit {
    pub(crate) action: Action,
    pub(crate) revision: Revision,
    /// Until then no other edit is taken. A later answer still counts, if no other edit was sent.
    pub(crate) until: Instant,
}

/// One registration. All of it is dropped when a new one replaces it.
#[derive(Clone, Debug)]
pub(crate) struct Registration {
    /// The plugin's name for it, `a<revision>` for a job that a user adds, `s<revision>` for one that was offered through
    /// its template.
    pub(crate) generation: String,
    pub(crate) binding: Binding,
    /// The registration of the template, if this is a job of one that takes part.
    pub(crate) parent: Option<Binding>,
    pub(crate) route: Route,
    pub(crate) stage: Stage,
    /// Of the last decision, policy or edit.
    pub(crate) revision: Revision,
    /// The last decision or policy that was sent; the answer to an older one says nothing any more.
    pub(crate) delivery: Option<DeliveryId>,
    /// Until then the answer to it, or the Add, is waited for. A job offered through its template must also be published.
    pub(crate) deadline: Option<Instant>,
    /// A change of the policy was sent and is not confirmed. Without a deadline it failed: the next command repeats it.
    pub(crate) policy_pending: bool,
    /// The user disabled it while it had not taken its settings: decisions say "disabled" until the plugin confirms it.
    pub(crate) disable_requested: bool,
    /// The Add that made it is saved: the plugin has the settings already, and decisions do not repeat them.
    pub(crate) add_saved: bool,
    pub(crate) edit: Option<Edit>,
    /// A user adds a job of the name of this hidden one, which stays if the plugin refuses.
    pub(crate) adding: Option<Edit>,
}

impl Registration {
    /// One that the plugin has published.
    pub fn published(generation: &str, binding: Binding, parent: Option<Binding>) -> Self {
        Self::new(
            generation,
            binding,
            parent,
            Route::Published,
            Stage::Adopted,
        )
    }

    /// One for a job that a user adds.
    pub fn adding(binding: Binding, parent: Option<Binding>, edit: Edit) -> Self {
        let generation = added(edit.revision);
        Self {
            revision: edit.revision,
            deadline: Some(edit.until),
            ..Self::new(&generation, binding, parent, Route::Private, Stage::Adding)
        }
    }

    /// One for a saved job that is offered through its template. The decision names it.
    pub fn offered(binding: Binding, parent: Binding) -> Self {
        Self::new(
            "",
            binding,
            Some(parent),
            Route::ViaTemplate,
            Stage::Pending,
        )
    }

    fn new(
        generation: &str,
        binding: Binding,
        parent: Option<Binding>,
        route: Route,
        stage: Stage,
    ) -> Self {
        Self {
            generation: generation.to_string(),
            binding,
            parent,
            route,
            stage,
            // no message has it
            revision: Revision(0),
            delivery: None,
            deadline: None,
            policy_pending: false,
            disable_requested: false,
            add_saved: false,
            edit: None,
            adding: None,
        }
    }

    /// The plugin has announced it under its generation, whether users see it or not.
    pub fn is_announced(&self) -> bool {
        matches!(self.route, Route::Published | Route::Hidden)
    }

    /// It is a job of this registration of its template, or of none.
    pub fn is_of(&self, parent: Option<Binding>) -> bool {
        self.parent.is_none() || self.parent == parent
    }

    /// The last decision went through the template: it made the generation.
    pub fn was_decided_via_template(&self) -> bool {
        self.generation == offered(self.revision)
    }

    /// An edit of a user is on its way.
    pub fn is_edited(&self, now: Instant) -> bool {
        let open = |e: &Option<Edit>| e.is_some_and(|e| now < e.until);
        open(&self.edit) || open(&self.adding)
    }

    /// Something is open: a decision, a policy, or an edit.
    pub fn is_busy(&self, now: Instant) -> bool {
        match self.stage {
            Stage::Adding | Stage::Pending | Stage::Uncertain => true,
            Stage::Adopted | Stage::Blocked => {
                self.route == Route::ViaTemplate || self.policy_pending || self.is_edited(now)
            }
            Stage::Removed => self.is_edited(now),
        }
    }

    /// Ends what waited too long. True when the job is incomplete now.
    pub fn expire(&mut self, now: Instant) -> bool {
        if self.deadline.is_none_or(|d| now < d) {
            return false;
        }
        self.deadline = None;
        let undecided = self.stage == Stage::Pending || self.route == Route::ViaTemplate;
        if undecided {
            self.stage = Stage::Uncertain;
        }
        // before an Add is saved and published there is nothing to repeat
        undecided || self.stage == Stage::Adding || self.policy_pending
    }
}

/// The generation of a job that a user adds.
pub(crate) fn added(revision: Revision) -> String {
    format!("a{revision}")
}

/// The generation of a saved job that is offered through its template.
pub(crate) fn offered(revision: Revision) -> String {
    format!("s{revision}")
}
