//! Durable harness routing policy and concise current-work instructions.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::database::OptionalExtension;
use devcoordinator2_api::agent_routing::{Action, Capabilities, Role, Rule, RuleInput, Scope};
use devcoordinator2_api::{ClientKind, ErrorCode, ProtocolError};

use crate::config::Config;
use crate::database::{Database, DatabaseError};
use crate::repository::agent_profiles;

const DEFAULT_EXPIRY_MS: u64 = 24 * 60 * 60 * 1000;
const DISCOVERY_REFRESH_INTERVAL_MS: u64 = 60 * 60 * 1000;
const DISCOVERY_RETRY_INTERVAL_MS: u64 = 60 * 1000;
const PROVIDERS: [ClientKind; 2] = [ClientKind::Codex, ClientKind::Antigravity];

#[derive(Default)]
struct Discovery {
    pending: VecDeque<ClientKind>,
    attempts: BTreeMap<&'static str, u64>,
}

impl Discovery {
    fn request(&mut self, harness: ClientKind, now_ms: u64) -> bool {
        if self.pending.contains(&harness)
            || self
                .attempts
                .get(harness_text(harness))
                .is_some_and(|last| now_ms.saturating_sub(*last) < DISCOVERY_RETRY_INTERVAL_MS)
        {
            return false;
        }
        self.pending.push_back(harness);
        true
    }
}

const DEFAULT_ROLES: &[(&str, &str)] = &[
    ("ui_design", "UI design"),
    ("ui_implementation", "UI implementation"),
    ("ui_audit", "UI audit"),
    ("backend_implementation", "Back-end implementation"),
    ("other_coding", "Other coding"),
    ("debugging", "Debugging"),
    ("testing", "Testing"),
    ("deploying", "Deploying"),
    ("architecture", "Architecture"),
    ("coordination", "Coordination"),
    ("project_management", "Project management"),
    ("verification", "Verification"),
    ("small_corrections", "Small corrections"),
];

#[derive(Clone)]
pub struct AgentRoutingService {
    database: Database,
    discovery: Arc<Mutex<Discovery>>,
    refresh_signal: Arc<tokio::sync::Notify>,
}

impl AgentRoutingService {
    pub fn new(database: Database) -> Result<Self, ProtocolError> {
        let service = Self {
            database,
            discovery: Default::default(),
            refresh_signal: Default::default(),
        };
        service.seed_roles()?;
        Ok(service)
    }

    fn seed_roles(&self) -> Result<(), ProtocolError> {
        let now = now_text();
        self.database
            .transaction(move |tx| {
                tx.execute_batch("LOCK TABLE agent_roles IN SHARE ROW EXCLUSIVE MODE")?;
                let count: i64 = tx.query_row("SELECT COUNT(*) FROM agent_roles", [], |r| r.get(0))?;
                if count == 0 {
                    for (position, (role_id, title)) in DEFAULT_ROLES.iter().enumerate() {
                        tx.execute(
                            "INSERT INTO agent_roles(role_id,title,position,retired,revision,created_at,updated_at) VALUES($1,$2,$3,0,1,$4,$4)",
                            crate::database::params![role_id, title, position as i64, now],
                        )?;
                    }
                }
                Ok(())
            })
            .map_err(db_error)
    }

    pub(crate) fn refresh_signal(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.refresh_signal)
    }

    /// Reads only nudge the existing maintenance job. The scheduler owns
    /// activation, admission and the durable single-worker lease.
    fn request_refresh(&self, current: &Capabilities, now_ms: u64) {
        if !current.fresh
            && PROVIDERS.contains(&current.harness)
            && self
                .discovery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .request(current.harness, now_ms)
        {
            self.refresh_signal.notify_one();
        }
    }

    pub(crate) fn refresh_capabilities(
        &self,
        config: &Config,
        now_ms: u64,
        budget: Duration,
    ) -> Result<(), ProtocolError> {
        let start = Instant::now();
        let reports = self
            .database
            .read(|c| {
                PROVIDERS
                    .into_iter()
                    .map(|h| read_capability(c, h, now_ms))
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(db_error)?;
        let harness = {
            let mut state = self
                .discovery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for current in reports {
                if !current.fresh
                    || current.reported_at_ms.is_none_or(|reported| {
                        now_ms.saturating_sub(reported) >= DISCOVERY_REFRESH_INTERVAL_MS
                    })
                {
                    state.request(current.harness, now_ms);
                } else {
                    // A local report may have satisfied the request meanwhile.
                    state.pending.retain(|h| *h != current.harness);
                }
            }
            let Some(harness) = state.pending.pop_front() else {
                return Ok(());
            };
            // Keep the remaining provider ahead of later requests, including
            // when a slow or unavailable first source is already due again.
            if !state.pending.is_empty() {
                self.refresh_signal.notify_one();
            }
            state.attempts.insert(harness_text(harness), now_ms);
            harness
        };
        // One external probe per turn. No lock or database connection spans it.
        let remaining = budget.saturating_sub(start.elapsed());
        if let Ok(discovered) =
            crate::capability_discovery::discover(config, harness, now_ms, remaining)
        {
            self.store_discovered(&discovered, harness_text(harness), now_ms)?;
            self.discovery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attempts
                .remove(harness_text(harness));
        }
        Ok(())
    }

    fn store_discovered(
        &self,
        capabilities: &Capabilities,
        source: &str,
        now_ms: u64,
    ) -> Result<(), ProtocolError> {
        let models_json = serde_json::to_string(&capabilities.models)
            .map_err(|_| invalid("cannot encode discovered models"))?;
        let efforts_json = serde_json::to_string(&capabilities.efforts)
            .map_err(|_| invalid("cannot encode discovered efforts"))?;
        let pairs_json = serde_json::to_string(&capabilities.pairs)
            .map_err(|_| invalid("cannot encode discovered capability pairs"))?;
        let harness = harness_text(capabilities.harness);
        let expires_at_ms = capabilities.expires_at_ms;
        let source = source.to_owned();
        // A report received during discovery wins over the older probe.
        self.database
            .maintenance(move |c| {
                c.execute(
                    "INSERT INTO agent_capabilities(harness,models_json,efforts_json,pairs_json,reported_at_ms,expires_at_ms,reported_by) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(harness) DO UPDATE SET models_json=excluded.models_json,efforts_json=excluded.efforts_json,pairs_json=excluded.pairs_json,reported_at_ms=excluded.reported_at_ms,expires_at_ms=excluded.expires_at_ms,reported_by=excluded.reported_by WHERE agent_capabilities.reported_at_ms < EXCLUDED.reported_at_ms",
                    crate::database::params![harness, models_json, efforts_json, pairs_json, now_ms as i64, expires_at_ms.map(|value| value as i64), source],
                )?;
                Ok(())
            })
            .map_err(db_error)
    }

    pub fn settings(
        &self,
        scope: Scope,
        repository_id: Option<String>,
        harness: ClientKind,
        now_ms: u64,
    ) -> Result<devcoordinator2_api::agent_routing::Settings, ProtocolError> {
        self.get_settings(
            devcoordinator2_api::params::AgentSettingsGet {
                scope,
                repository_id,
                harness,
                include_repositories: false,
                after_repository_id: None,
            },
            now_ms,
        )
    }

    pub(crate) fn get_settings(
        &self,
        input: devcoordinator2_api::params::AgentSettingsGet,
        now_ms: u64,
    ) -> Result<devcoordinator2_api::agent_routing::Settings, ProtocolError> {
        let scope = input.scope;
        let harness = input.harness;
        let requested = normalize_repo(scope, input.repository_id)?;
        if input.after_repository_id.as_ref().is_some_and(|id| {
            !input.include_repositories
                || id.is_empty()
                || id.len() > 128
                || id.chars().any(char::is_control)
        }) {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "a repository cursor requires a valid profile page request",
            ));
        }
        let harness_text = harness_text(harness);
        let (
            repo,
            page,
            roles,
            roles_revision,
            global_rules,
            repository_rules,
            global_revision,
            repository_revision,
            capability,
        ) = self
            .database
            .read_transaction(move |c| {
                c.execute_batch("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")?;
                let repo = if scope == Scope::Repository {
                    agent_profiles::profile(c, &requested, harness_text)?
                } else {
                    requested
                };
                let page = input
                    .include_repositories
                    .then(|| {
                        agent_profiles::choices(
                            c,
                            input.after_repository_id.as_deref().unwrap_or_default(),
                            harness_text,
                        )
                    })
                    .transpose()?;
                let roles = read_roles(c)?;
                let roles_revision: u32 = c.query_row(
                    "SELECT COALESCE(MAX(revision),0) FROM agent_roles",
                    [],
                    |r| r.get(0),
                )?;
                let global = read_rules(c, "global", "", harness_text)?;
                let repository = if repo.is_empty() {
                    None
                } else {
                    Some(read_rules(c, "repository", &repo, harness_text)?)
                };
                let capability = read_capability(c, harness, now_ms)?;
                Ok((
                    repo,
                    page,
                    roles,
                    roles_revision,
                    global.0,
                    repository.as_ref().map(|value| value.0.clone()),
                    global.1,
                    repository.map(|value| value.1),
                    capability,
                ))
            })
            .map_err(db_error)?;
        self.request_refresh(&capability, now_ms);
        // The global editor owns its rules. A repository inherits both
        // explicit global rules and the built-in fallback until it saves
        // an override of its own for that exact role.
        let inherits_global = scope == Scope::Repository;
        let mut effective = BTreeMap::new();
        for rule in global_rules {
            effective.insert(rule.role_id.clone(), (rule, inherits_global));
        }
        if let Some(repository_rules) = repository_rules {
            for rule in repository_rules {
                effective.insert(rule.role_id.clone(), (rule, false));
            }
        }
        let rules = roles
            .iter()
            .filter(|role| !role.retired)
            .map(|role| {
                if let Some((rule, inherited)) = effective.remove(&role.role_id) {
                    let stale = rule.model.as_ref().is_some_and(|model| {
                        !capability.fresh
                            || !capability.models.iter().any(|candidate| candidate == model)
                            || rule.effort.as_ref().is_none_or(|effort| {
                                !capability
                                    .efforts
                                    .iter()
                                    .any(|candidate| candidate == effort)
                            })
                            || (!capability.pairs.is_empty()
                                && rule.effort.as_ref().is_none_or(|effort| {
                                    !capability
                                        .pairs
                                        .iter()
                                        .any(|pair| &pair.model == model && &pair.effort == effort)
                                }))
                    });
                    Rule {
                        role_id: rule.role_id,
                        action: rule.action,
                        model: rule.model,
                        effort: rule.effort,
                        inherited,
                        stale,
                    }
                } else {
                    Rule {
                        role_id: role.role_id.clone(),
                        action: Action::NeverSpawn,
                        model: None,
                        effort: None,
                        inherited: inherits_global,
                        stale: false,
                    }
                }
            })
            .collect();
        let revision = if scope == Scope::Repository {
            repository_revision.unwrap_or(0)
        } else {
            global_revision
        };
        Ok(devcoordinator2_api::agent_routing::Settings {
            scope,
            repository_id: (!repo.is_empty()).then_some(repo),
            harness,
            revision,
            roles_revision,
            roles,
            rules,
            capabilities: capability,
            next_repository_id: page.as_ref().and_then(|p| p.next.clone()),
            repositories: page.map(|p| p.repositories),
        })
    }

    pub fn save_settings(
        &self,
        input: devcoordinator2_api::params::AgentSettingsSave,
        actor: &str,
        now_ms: u64,
    ) -> Result<devcoordinator2_api::agent_routing::Settings, ProtocolError> {
        if input.expected_runtime_revision.is_some()
            && (input.scope != Scope::Global
                || !matches!(
                    input.harness,
                    ClientKind::Codex | ClientKind::Claude | ClientKind::Antigravity
                ))
        {
            return Err(invalid(
                "a Telegram provider requires a supported global harness",
            ));
        }
        let repo = normalize_repo(input.scope, input.repository_id)?;
        let harness_text = harness_text(input.harness);
        if input.scope == Scope::Global && input.expected_repository_id.is_some() {
            return Err(invalid("global settings cannot pin a repository"));
        }
        let rules_json = serde_json::to_string(&input.rules)
            .map_err(|_| invalid("cannot encode routing rules"))?;
        let scope_text = scope_text(input.scope);
        let repo_for_write = input.expected_repository_id.unwrap_or_else(|| repo.clone());
        let actor = actor.to_owned();
        let now = now_text();
        self.database
            .transaction(|tx| {
                // A reset may make a copy start following its root. Serialize
                // both IDs in a fixed order and re-check the intended target
                // after waiting, even if the two revisions happen to match.
                for id in BTreeSet::from([&repo, &repo_for_write]) {
                    tx.query_row(
                        "SELECT pg_advisory_xact_lock(hashtextextended('routing:'||$1||':'||$2||':'||$3,0))",
                        crate::database::params![scope_text, id, harness_text],
                        |_| Ok(()),
                    )?;
                }
                if input.scope == Scope::Repository
                    && agent_profiles::profile(tx, &repo, harness_text)? != repo_for_write
                {
                    return Err(invalid("reload agent settings because the repository profile changed").into());
                }
                let current: Option<u32> = tx
                    .query_row(
                        "SELECT revision FROM agent_routing_settings WHERE scope=$1 AND repository_id=$2 AND harness=$3",
                        crate::database::params![scope_text, repo_for_write, harness_text],
                        |r| r.get(0),
                    )
                    .optional()?;
                if current.unwrap_or(0) != input.expected_revision {
                    return Err(invalid("agent settings revision conflict").into());
                }
                if let Some(expected)=input.expected_runtime_revision {
                    let changed=tx.execute("UPDATE agent_runtime_settings SET provider=$1,revision=revision+1,updated_at=$2,updated_by=$3 WHERE singleton=1 AND revision=$4",
                        crate::database::params![harness_text,now,actor,expected])?;
                    if changed==0 {return Err(invalid("Telegram settings changed, reload before saving").into());}
                    let changed=tx.execute("UPDATE agent_runtime_session SET provider=$1,provider_session_id=CASE WHEN provider=$1 THEN provider_session_id ELSE NULL END,status='stopped',last_error=NULL,updated_at=$2 WHERE singleton=1 AND active_request_id IS NULL",
                        crate::database::params![harness_text,now])?;
                    if changed==0 {return Err(invalid("wait for the active turn before switching provider").into());}
                }
                let capability = read_capability(tx, input.harness, now_ms)?;
                validate_rules(&input.rules, &capability, &read_roles(tx)?)?;
                let revision = input.expected_revision.checked_add(1)
                    .ok_or_else(|| invalid("agent settings revision limit reached"))?;

                tx.execute(
                    "INSERT INTO agent_routing_settings(scope,repository_id,harness,revision,rules_json,updated_at,updated_by) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(scope,repository_id,harness) DO UPDATE SET revision=excluded.revision,rules_json=excluded.rules_json,updated_at=excluded.updated_at,updated_by=excluded.updated_by",
                    crate::database::params![scope_text, repo_for_write, harness_text, revision, rules_json, now, actor],
                )?;
                tx.execute(
                    "INSERT INTO agent_routing_history(scope,repository_id,harness,revision,rules_json,actor,created_at) VALUES($1,$2,$3,$4,$5,$6,$7)",
                    crate::database::params![scope_text, repo_for_write, harness_text, revision, rules_json, actor, now],
                )?;
                Ok(())
            })
            .map_err(db_error)?;
        self.settings(
            input.scope,
            (!repo.is_empty()).then_some(repo),
            input.harness,
            now_ms,
        )
    }

    pub fn roles(&self) -> Result<Vec<Role>, ProtocolError> {
        self.database.read(|c| read_roles(c)).map_err(db_error)
    }

    pub fn save_roles(
        &self,
        input: devcoordinator2_api::params::AgentRolesSave,
        actor: &str,
    ) -> Result<(u32, Vec<Role>), ProtocolError> {
        let mut ids = BTreeSet::new();
        for role in &input.roles {
            if !valid_role_id(&role.role_id)
                || role.title.trim().is_empty()
                || role.title.len() > 200
            {
                return Err(invalid(
                    "role identifiers and titles must be non-empty and bounded",
                ));
            }
            if !ids.insert(role.role_id.clone()) {
                return Err(invalid("role identifiers must be unique"));
            }
        }
        let actor = actor.to_owned();
        let now = now_text();
        let result = self.database.transaction(move |tx| {
            tx.execute_batch("LOCK TABLE agent_roles IN SHARE ROW EXCLUSIVE MODE")?;
            let current: u32 = tx.query_row("SELECT COALESCE(MAX(revision),0) FROM agent_roles", [], |r| r.get(0))?;
            if current != input.expected_revision {
                return Err(invalid("agent role revision conflict").into());
            }
            let revision = current + 1;
            for role in &input.roles {
                tx.execute(
                    "INSERT INTO agent_roles(role_id,title,position,retired,revision,created_at,updated_at) VALUES($1,$2,$3,$4,$5,$6,$6) ON CONFLICT(role_id) DO UPDATE SET title=excluded.title,position=excluded.position,retired=excluded.retired,revision=excluded.revision,updated_at=excluded.updated_at",
                    crate::database::params![role.role_id, role.title, role.position, role.retired, revision, now],
                )?;
                tx.execute(
                    "INSERT INTO agent_role_history(role_id,title,position,retired,revision,actor,created_at) VALUES($1,$2,$3,$4,$5,$6,$7)",
                    crate::database::params![role.role_id, role.title, role.position, role.retired, revision, actor, now],
                )?;
            }
            Ok(revision)
        }).map_err(db_error)?;
        Ok((result, self.roles()?))
    }

    pub fn report_capabilities(
        &self,
        input: devcoordinator2_api::params::AgentCapabilitiesReport,
        caller_kind: ClientKind,
        actor: &str,
        now_ms: u64,
    ) -> Result<Capabilities, ProtocolError> {
        if input.harness != caller_kind && caller_kind != ClientKind::Other {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "a harness may report only its own capabilities",
            ));
        }
        let models = unique_bounded(input.models, 256, "models")?;
        let efforts = unique_bounded(input.efforts, 64, "efforts")?;
        for pair in &input.pairs {
            if !models.contains(&pair.model) || !efforts.contains(&pair.effort) {
                return Err(invalid(
                    "capability pairs must reference reported models and efforts",
                ));
            }
        }
        let expires = input.expires_at_ms.or(Some(now_ms + DEFAULT_EXPIRY_MS));
        let models_json =
            serde_json::to_string(&models).map_err(|_| invalid("cannot encode models"))?;
        let efforts_json =
            serde_json::to_string(&efforts).map_err(|_| invalid("cannot encode efforts"))?;
        let pairs_json = serde_json::to_string(&input.pairs)
            .map_err(|_| invalid("cannot encode capability pairs"))?;
        let harness = harness_text(input.harness);
        let actor = actor.to_owned();
        self.database.call(move |c| {
            c.execute("INSERT INTO agent_capabilities(harness,models_json,efforts_json,pairs_json,reported_at_ms,expires_at_ms,reported_by) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(harness) DO UPDATE SET models_json=excluded.models_json,efforts_json=excluded.efforts_json,pairs_json=excluded.pairs_json,reported_at_ms=excluded.reported_at_ms,expires_at_ms=excluded.expires_at_ms,reported_by=excluded.reported_by", crate::database::params![harness,models_json,efforts_json,pairs_json,now_ms as i64,expires.map(|value| value as i64),actor])?;
            Ok(())
        }).map_err(db_error)?;
        self.database
            .read(move |c| read_capability(c, input.harness, now_ms))
            .map_err(db_error)
    }

    pub fn instruction(
        &self,
        repository_id: Option<String>,
        harness: ClientKind,
        model: Option<String>,
        effort: Option<String>,
        now_ms: u64,
    ) -> Result<devcoordinator2_api::results::AgentInstruction, ProtocolError> {
        let scope = if repository_id.is_some() {
            Scope::Repository
        } else {
            Scope::Global
        };
        let settings = self.settings(scope, repository_id.clone(), harness, now_ms)?;
        let current_model = model;
        let current_effort = effort;
        let mut assignments = Vec::new();
        for role in settings.roles.iter().filter(|role| !role.retired) {
            let rule = settings
                .rules
                .iter()
                .find(|r| r.role_id == role.role_id)
                .cloned()
                .ok_or_else(|| invalid("active agent role has no effective rule"))?;
            let (resolved, reason) = match rule.action {
                Action::NeverSpawn => (true, Some("owned".to_owned())),
                Action::AlwaysSpawn => (true, Some("spawn".to_owned())),
                Action::SkipIfModelMatches => match (&current_model, &rule.model) {
                    (Some(current), Some(target)) if current == target => {
                        (true, Some("owned".to_owned()))
                    }
                    (Some(_), Some(_)) => (true, Some("spawn".to_owned())),
                    _ => (false, Some("current model is unavailable".to_owned())),
                },
                Action::SkipIfModelAndEffortMatches => {
                    match (&current_model, &current_effort, &rule.model, &rule.effort) {
                        (Some(cm), Some(ce), Some(tm), Some(te)) if cm == tm && ce == te => {
                            (true, Some("owned".to_owned()))
                        }
                        (Some(_), Some(_), Some(_), Some(_)) => (true, Some("spawn".to_owned())),
                        _ => (
                            false,
                            Some("current model and effort are unavailable".to_owned()),
                        ),
                    }
                }
            };
            assignments.push(devcoordinator2_api::results::AgentAssignment {
                role_id: role.role_id.clone(),
                title: role.title.clone(),
                action: rule.action,
                model: rule.model,
                effort: rule.effort,
                resolved,
                reason,
            });
        }
        let owned: Vec<_> = assignments
            .iter()
            .filter(|a| a.resolved && a.reason.as_deref() == Some("owned"))
            .map(|a| a.title.clone())
            .collect();
        let unresolved: Vec<_> = assignments
            .iter()
            .filter(|a| !a.resolved)
            .map(|a| a.title.clone())
            .collect();
        let text = if current_model.is_some() && current_effort.is_some() {
            let prefix = format!(
                "You ({} {}) own: {}.",
                current_model.as_deref().unwrap_or("current model"),
                current_effort.as_deref().unwrap_or("current effort"),
                if owned.is_empty() {
                    "no roles".to_owned()
                } else {
                    owned.join(", ")
                }
            );
            let mut spawn_groups: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
            for assignment in assignments.iter().filter(|assignment| {
                assignment.resolved && assignment.reason.as_deref() == Some("spawn")
            }) {
                if let (Some(model), Some(effort)) = (&assignment.model, &assignment.effort) {
                    spawn_groups
                        .entry((model.clone(), effort.clone()))
                        .or_default()
                        .push(assignment.title.clone());
                }
            }
            let spawn = if spawn_groups.is_empty() {
                String::new()
            } else {
                spawn_groups
                    .into_iter()
                    .map(|((model, effort), roles)| {
                        format!(
                            " Spawn {} {} agent for: {}.",
                            model,
                            effort,
                            roles.join(", ")
                        )
                    })
                    .collect::<String>()
            };
            let pending = if unresolved.is_empty() {
                String::new()
            } else {
                format!(
                    " Conditional roles unresolved until current metadata is available: {}.",
                    unresolved.join(", ")
                )
            };
            format!("{}{}{}", prefix, spawn, pending)
        } else {
            format!(
                "Follow the configured routing rules. Current model and effort are unavailable; conditional ownership remains unresolved{}.",
                if unresolved.is_empty() {
                    String::new()
                } else {
                    format!(" for {}", unresolved.join(", "))
                }
            )
        };
        Ok(devcoordinator2_api::results::AgentInstruction {
            repository_id,
            harness,
            current_model,
            current_effort,
            assignments,
            text,
            cache_expires_at_ms: settings.capabilities.expires_at_ms,
        })
    }
}

fn validate_rules(
    rules: &[RuleInput],
    capability: &Capabilities,
    roles: &[Role],
) -> Result<(), ProtocolError> {
    let ids: BTreeSet<_> = roles
        .iter()
        .filter(|r| !r.retired)
        .map(|r| r.role_id.as_str())
        .collect();
    let mut seen = BTreeSet::new();
    for rule in rules {
        if !ids.contains(rule.role_id.as_str()) || !seen.insert(rule.role_id.clone()) {
            return Err(invalid(
                "routing rules must reference each active role at most once",
            ));
        }
        let needs_target = !matches!(rule.action, Action::NeverSpawn);
        if needs_target && (rule.model.is_none() || rule.effort.is_none()) {
            return Err(invalid("spawn rules require both model and effort"));
        }
        if !needs_target && (rule.model.is_some() || rule.effort.is_some()) {
            return Err(invalid("never-spawn rules cannot carry a target"));
        }
        if let (Some(model), Some(effort)) = (&rule.model, &rule.effort)
            && (!capability.fresh
                || !capability.models.contains(model)
                || !capability.efforts.contains(effort)
                || (!capability.pairs.is_empty()
                    && !capability
                        .pairs
                        .iter()
                        .any(|pair| &pair.model == model && &pair.effort == effort)))
        {
            return Err(invalid(
                "target model and effort are not present in a fresh capability report",
            ));
        }
    }
    Ok(())
}

fn unique_bounded(
    values: Vec<String>,
    max: usize,
    name: &str,
) -> Result<Vec<String>, ProtocolError> {
    if values.len() > max
        || values.iter().any(|value| {
            value.trim().is_empty() || value.len() > 160 || value.chars().any(char::is_control)
        })
    {
        return Err(invalid(format!("{name} are empty or exceed the limit")));
    }
    let mut seen = BTreeSet::new();
    for value in &values {
        if !seen.insert(value.clone()) {
            return Err(invalid(format!("{name} must be unique")));
        }
    }
    Ok(values)
}

fn read_roles(c: &crate::database::Connection) -> Result<Vec<Role>, DatabaseError> {
    let mut q = c.prepare(
        "SELECT role_id,title,position,retired FROM agent_roles ORDER BY position,role_id",
    )?;
    Ok(q.query_map([], |r| {
        Ok(Role {
            role_id: r.get(0)?,
            title: r.get(1)?,
            position: r.get(2)?,
            retired: r.get::<_, i64>(3)? != 0,
        })
    })?
    .collect::<Result<Vec<_>, _>>()?)
}

fn read_rules(
    c: &crate::database::Connection,
    scope: &str,
    repository_id: &str,
    harness: &str,
) -> Result<(Vec<RuleInput>, u32), DatabaseError> {
    let row: Option<(u32,String)> = c.query_row("SELECT revision,rules_json FROM agent_routing_settings WHERE scope=$1 AND repository_id=$2 AND harness=$3", crate::database::params![scope,repository_id,harness], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
    match row {
        Some((revision, json)) => Ok((
            serde_json::from_str(&json)
                .map_err(|_| DatabaseError::Domain(invalid("stored routing rules are invalid")))?,
            revision,
        )),
        None => Ok((Vec::new(), 0)),
    }
}

pub(crate) fn read_capability(
    c: &crate::database::Connection,
    harness: ClientKind,
    now_ms: u64,
) -> Result<Capabilities, DatabaseError> {
    let row: Option<(String,String,String,i64,Option<i64>)> = c.query_row("SELECT models_json,efforts_json,pairs_json,reported_at_ms,expires_at_ms FROM agent_capabilities WHERE harness=$1", [harness_text(harness)], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
    let Some((models, efforts, pairs, reported_at_ms, expires_at_ms)) = row else {
        return Ok(Capabilities {
            harness,
            models: Vec::new(),
            efforts: Vec::new(),
            pairs: Vec::new(),
            reported_at_ms: None,
            expires_at_ms: None,
            fresh: false,
        });
    };
    let reported_at_ms = u64::try_from(reported_at_ms).unwrap_or(0);
    let expires_at_ms = expires_at_ms.map(|value| u64::try_from(value).unwrap_or(0));
    Ok(Capabilities {
        harness,
        models: serde_json::from_str(&models)
            .map_err(|_| DatabaseError::Domain(invalid("stored models are invalid")))?,
        efforts: serde_json::from_str(&efforts)
            .map_err(|_| DatabaseError::Domain(invalid("stored efforts are invalid")))?,
        pairs: serde_json::from_str(&pairs)
            .map_err(|_| DatabaseError::Domain(invalid("stored capability pairs are invalid")))?,
        reported_at_ms: Some(reported_at_ms),
        expires_at_ms,
        fresh: expires_at_ms.is_none_or(|expires| expires > now_ms),
    })
}

fn scope_text(scope: Scope) -> &'static str {
    if scope == Scope::Global {
        "global"
    } else {
        "repository"
    }
}
fn normalize_repo(scope: Scope, repository_id: Option<String>) -> Result<String, ProtocolError> {
    match (scope, repository_id) {
        (Scope::Global, None) => Ok(String::new()),
        (Scope::Global, Some(_)) => Err(invalid("global settings cannot include a repository")),
        (Scope::Repository, Some(id)) if !id.trim().is_empty() => Ok(id),
        (Scope::Repository, Some(_)) => Err(invalid("repository settings require a repository")),
        (Scope::Repository, None) => Err(invalid("repository settings require a repository")),
    }
}
fn harness_text(harness: ClientKind) -> &'static str {
    match harness {
        ClientKind::Codex => "codex",
        ClientKind::Claude => "claude",
        ClientKind::Cursor => "cursor",
        ClientKind::Antigravity => "antigravity",
        ClientKind::Other => "other",
        ClientKind::Human => "human",
        ClientKind::Edge => "edge",
    }
}
fn now_text() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}
fn invalid(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::ConfigurationInvalid, message)
}
fn db_error(error: DatabaseError) -> ProtocolError {
    match error {
        DatabaseError::Domain(error) => error,
        other => ProtocolError::new(ErrorCode::InternalError, other.to_string()),
    }
}

fn valid_role_id(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_lowercase())
        && chars.all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        })
        && value.len() <= 80
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::tempdir;

    fn capability_config(
        root: &std::path::Path,
        codex_home: std::path::PathBuf,
        executable: std::path::PathBuf,
    ) -> Config {
        Config {
            socket_path: root.join("daemon.sock"),
            sandbox_bridge_dir: root.join("bridge"),
            state_dir: root.join("state"),
            unit_prefix: "fixture".into(),
            slice_name: "fixture.slice".into(),
            client_group: "clients".into(),
            port_range: (40000, 40100),
            base_domain: "example.test".into(),
            edge_uid: None,
            admin_emails: Vec::new(),
            telegram_token_file: None,
            telegram_api: "https://api.telegram.org".into(),
            bugs_dir: root.join("bugs"),
            compose_env_allowlist_file: None,
            compose_env_authorizations: HashSet::new(),
            codex_usage_sources_file: None,
            codex_usage_sources: vec![crate::config::CodexUsageSource {
                api_socket: None,
                uid: rustix::process::getuid().as_raw(),
                codex_home,
                executable,
            }],
        }
    }

    #[test]
    fn capability_report_save_and_instruction_resolve_conditional_rules() {
        let temp = tempdir().unwrap();
        let database = Database::open(temp.path().join("authority.sqlite3")).unwrap();
        let service = AgentRoutingService::new(database).unwrap();
        let caps = service
            .report_capabilities(
                devcoordinator2_api::params::AgentCapabilitiesReport {
                    harness: ClientKind::Codex,
                    models: vec!["gpt-6-astra".into(), "gpt-6.1-sol".into()],
                    efforts: vec!["high".into(), "max".into()],
                    pairs: vec![devcoordinator2_api::agent_routing::Pair {
                        model: "gpt-6.1-sol".into(),
                        effort: "max".into(),
                    }],
                    expires_at_ms: Some(10_000),
                },
                ClientKind::Codex,
                "uid:1",
                1,
            )
            .unwrap();
        assert!(caps.fresh);
        let saved = service
            .save_settings(
                devcoordinator2_api::params::AgentSettingsSave {
                    expected_runtime_revision: None,
                    scope: Scope::Global,
                    repository_id: None,
                    expected_repository_id: None,
                    harness: ClientKind::Codex,
                    expected_revision: 0,
                    rules: vec![RuleInput {
                        role_id: "backend_implementation".into(),
                        action: Action::AlwaysSpawn,
                        model: Some("gpt-6.1-sol".into()),
                        effort: Some("max".into()),
                    }],
                },
                "uid:1",
                1,
            )
            .unwrap();
        assert_eq!(saved.revision, 1);
        let instruction = service
            .instruction(
                None,
                ClientKind::Codex,
                Some("gpt-6-astra".into()),
                Some("high".into()),
                1,
            )
            .unwrap();
        assert!(instruction.text.contains("Spawn gpt-6.1-sol max agent"));
        assert!(
            instruction
                .assignments
                .iter()
                .any(|assignment| assignment.role_id == "backend_implementation"
                    && assignment.resolved)
        );
    }

    #[test]
    fn stale_capabilities_block_new_spawn_targets() {
        let temp = tempdir().unwrap();
        let database = Database::open(temp.path().join("authority.sqlite3")).unwrap();
        let service = AgentRoutingService::new(database).unwrap();
        let error = service
            .save_settings(
                devcoordinator2_api::params::AgentSettingsSave {
                    expected_runtime_revision: None,
                    scope: Scope::Global,
                    repository_id: None,
                    expected_repository_id: None,
                    harness: ClientKind::Codex,
                    expected_revision: 0,
                    rules: vec![RuleInput {
                        role_id: "testing".into(),
                        action: Action::AlwaysSpawn,
                        model: Some("gpt-6.1-sol".into()),
                        effort: Some("max".into()),
                    }],
                },
                "uid:1",
                1,
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    }

    #[test]
    fn conditional_rules_stay_unresolved_without_current_metadata_and_revisions_conflict() {
        let temp = tempdir().unwrap();
        let database = Database::open(temp.path().join("authority.sqlite3")).unwrap();
        let runtime =
            crate::persistent_agent::PersistentAgentService::new(database.clone()).unwrap();
        let service = AgentRoutingService::new(database).unwrap();
        service
            .report_capabilities(
                devcoordinator2_api::params::AgentCapabilitiesReport {
                    harness: ClientKind::Codex,
                    models: vec!["gpt-6-astra".into()],
                    efforts: vec!["high".into()],
                    pairs: vec![devcoordinator2_api::agent_routing::Pair {
                        model: "gpt-6-astra".into(),
                        effort: "high".into(),
                    }],
                    expires_at_ms: Some(10_000),
                },
                ClientKind::Codex,
                "uid:1",
                1,
            )
            .unwrap();
        service
            .save_settings(
                devcoordinator2_api::params::AgentSettingsSave {
                    expected_runtime_revision: None,
                    scope: Scope::Global,
                    repository_id: None,
                    expected_repository_id: None,
                    harness: ClientKind::Codex,
                    expected_revision: 0,
                    rules: vec![RuleInput {
                        role_id: "testing".into(),
                        action: Action::SkipIfModelMatches,
                        model: Some("gpt-6-astra".into()),
                        effort: Some("high".into()),
                    }],
                },
                "uid:1",
                1,
            )
            .unwrap();
        let instruction = service
            .instruction(None, ClientKind::Codex, None, None, 1)
            .unwrap();
        let assignment = instruction
            .assignments
            .iter()
            .find(|assignment| assignment.role_id == "testing")
            .unwrap();
        assert!(!assignment.resolved);
        assert!(
            assignment
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("unavailable")
        );
        let conflict = service.save_settings(
            devcoordinator2_api::params::AgentSettingsSave {
                expected_runtime_revision: None,
                scope: Scope::Global,
                repository_id: None,
                expected_repository_id: None,
                harness: ClientKind::Codex,
                expected_revision: 0,
                rules: vec![],
            },
            "uid:1",
            1,
        );
        assert_eq!(conflict.unwrap_err().code, ErrorCode::ConfigurationInvalid);
        let change = |expected| devcoordinator2_api::params::AgentSettingsSave {
            scope: Scope::Global,
            repository_id: None,
            expected_repository_id: None,
            harness: ClientKind::Claude,
            expected_revision: 0,
            expected_runtime_revision: Some(expected),
            rules: vec![],
        };
        assert!(service.save_settings(change(1), "uid:1", 1).is_err());
        assert_eq!(
            runtime.settings().unwrap().provider,
            devcoordinator2_api::persistent_agent::Provider::Codex
        );
        let saved = service.save_settings(change(0), "uid:1", 1).unwrap();
        assert_eq!(saved.revision, 1);
        let current = runtime.settings().unwrap();
        assert_eq!(
            current.provider,
            devcoordinator2_api::persistent_agent::Provider::Claude
        );
        assert_eq!(current.revision, 1);
        assert_eq!(runtime.session().unwrap().provider, current.provider);
    }

    #[test]
    fn automatic_codex_discovery_refreshes_expiry_and_persists_exact_pairs() {
        let temp = tempdir().unwrap();
        let codex_home = temp.path().join("codex-home");
        std::fs::create_dir(&codex_home).unwrap();
        let catalog = codex_home.join("catalog.json");
        let count = codex_home.join("calls");
        let executable = temp.path().join("codex-fixture");
        std::fs::write(
            &executable,
            "#!/bin/sh\ncount=\"$CODEX_HOME/calls\"\nn=$(cat \"$count\" 2>/dev/null || printf 0)\nprintf '%s' \"$((n + 1))\" > \"$count\"\ncat \"$CODEX_HOME/catalog.json\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            &catalog,
            r#"{"models":[{"slug":"fixture-model","visibility":"list","supported_reasoning_levels":[{"effort":"high"}]}]}"#,
        )
        .unwrap();
        let config = capability_config(temp.path(), codex_home, executable);
        let service = AgentRoutingService::new(
            crate::database::Database::open(temp.path().join("authority.sqlite3")).unwrap(),
        )
        .unwrap();
        let refresh = |now| {
            service
                .refresh_capabilities(&config, now, Duration::from_secs(10))
                .unwrap();
            service
                .settings(Scope::Global, None, ClientKind::Codex, now)
                .unwrap()
                .capabilities
        };
        let first = refresh(1_000);
        assert!(first.fresh);
        assert_eq!(first.models, vec!["fixture-model"]);
        assert_eq!(first.efforts, vec!["high"]);
        assert_eq!(first.pairs.len(), 1);
        assert_eq!(std::fs::read_to_string(&count).unwrap(), "1");

        let cached = refresh(1_001);
        assert!(cached.fresh);
        assert_eq!(std::fs::read_to_string(&count).unwrap(), "1");
        let saved = service
            .save_settings(
                devcoordinator2_api::params::AgentSettingsSave {
                    expected_runtime_revision: None,
                    scope: Scope::Global,
                    repository_id: None,
                    expected_repository_id: None,
                    harness: ClientKind::Codex,
                    expected_revision: 0,
                    rules: vec![RuleInput {
                        role_id: "backend_implementation".into(),
                        action: Action::AlwaysSpawn,
                        model: Some("fixture-model".into()),
                        effort: Some("high".into()),
                    }],
                },
                "uid:fixture",
                1_001,
            )
            .unwrap();
        let settings = service
            .settings(Scope::Global, None, ClientKind::Codex, 1_001)
            .unwrap();
        let rule = settings
            .rules
            .iter()
            .find(|rule| rule.role_id == "backend_implementation")
            .unwrap();
        assert_eq!(saved.revision, 1);
        assert!(!rule.stale);
        assert_eq!(rule.model.as_deref(), Some("fixture-model"));
        assert_eq!(rule.effort.as_deref(), Some("high"));

        std::fs::write(
            &catalog,
            r#"{"models":[{"slug":"fixture-next","visibility":"list","supported_reasoning_levels":[{"effort":"max"}]}]}"#,
        )
        .unwrap();
        let refreshed = refresh(1_000 + DEFAULT_EXPIRY_MS + 1);
        assert!(refreshed.fresh);
        assert_eq!(refreshed.models, vec!["fixture-next"]);
        assert_eq!(std::fs::read_to_string(&count).unwrap(), "2");
        let stale = service
            .settings(
                Scope::Global,
                None,
                ClientKind::Codex,
                1_000 + DEFAULT_EXPIRY_MS + 1,
            )
            .unwrap();
        assert!(
            stale
                .rules
                .iter()
                .find(|rule| rule.role_id == "backend_implementation")
                .unwrap()
                .stale
        );
        service
            .save_settings(
                devcoordinator2_api::params::AgentSettingsSave {
                    expected_runtime_revision: None,
                    scope: Scope::Global,
                    repository_id: None,
                    expected_repository_id: None,
                    harness: ClientKind::Codex,
                    expected_revision: saved.revision,
                    rules: vec![RuleInput {
                        role_id: "backend_implementation".into(),
                        action: Action::AlwaysSpawn,
                        model: Some("fixture-next".into()),
                        effort: Some("max".into()),
                    }],
                },
                "uid:fixture",
                1_000 + DEFAULT_EXPIRY_MS + 1,
            )
            .unwrap();
        let reloaded = service
            .settings(
                Scope::Global,
                None,
                ClientKind::Codex,
                1_000 + DEFAULT_EXPIRY_MS + 1,
            )
            .unwrap();
        let rule = reloaded
            .rules
            .iter()
            .find(|rule| rule.role_id == "backend_implementation")
            .unwrap();
        assert!(!rule.stale);
        assert_eq!(rule.model.as_deref(), Some("fixture-next"));
        assert_eq!(rule.effort.as_deref(), Some("max"));
    }

    #[test]
    fn automatic_discovery_failure_preserves_empty_capability_state() {
        let temp = tempdir().unwrap();
        let codex_home = temp.path().join("codex-home");
        std::fs::create_dir(&codex_home).unwrap();
        let executable = temp.path().join("codex-failure");
        std::fs::write(&executable, "#!/bin/sh\nexit 17\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = capability_config(temp.path(), codex_home, executable);
        let service = AgentRoutingService::new(
            crate::database::Database::open(temp.path().join("authority.sqlite3")).unwrap(),
        )
        .unwrap();
        let budget = Duration::from_secs(10);
        service
            .refresh_capabilities(&config, 2_000, budget)
            .unwrap();
        let capabilities = service
            .settings(Scope::Global, None, ClientKind::Codex, 2_000)
            .unwrap()
            .capabilities;
        assert!(!capabilities.fresh);
        assert!(capabilities.models.is_empty());
        assert!(capabilities.pairs.is_empty());
        // Both provider slots remain due after a long, busy maintenance
        // interval. A failing first source must not starve the second one.
        service
            .refresh_capabilities(&config, 2_000 + DISCOVERY_REFRESH_INTERVAL_MS, budget)
            .unwrap();
        service
            .refresh_capabilities(&config, 2_000 + 2 * DISCOVERY_REFRESH_INTERVAL_MS, budget)
            .unwrap();
        assert!(
            service
                .discovery
                .lock()
                .unwrap()
                .attempts
                .contains_key("antigravity")
        );
    }

    #[test]
    fn installed_codex_debug_models_catalog_is_consumable_when_available() {
        let Some(executable) = std::env::var_os("PATH")
            .into_iter()
            .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
            .map(|path| path.join("codex"))
            .find(|candidate| candidate.is_file())
        else {
            return;
        };
        let temp = tempdir().unwrap();
        let home = crate::usage::user_record(rustix::process::getuid().as_raw())
            .unwrap()
            .home;
        let config = capability_config(
            temp.path(),
            std::path::PathBuf::from(home).join(".codex"),
            executable,
        );
        let capabilities = crate::capability_discovery::discover(
            &config,
            ClientKind::Codex,
            3_000,
            Duration::from_secs(10),
        )
        .expect("installed Codex debug models catalog should be readable");
        assert!(capabilities.fresh);
        assert!(!capabilities.models.is_empty());
        assert!(!capabilities.efforts.is_empty());
        assert!(!capabilities.pairs.is_empty());
    }
}
