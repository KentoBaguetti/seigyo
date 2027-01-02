mod install;
mod inventory;
pub mod screen;

use crate::{launch::Choices, watchdog::WatchdogHandle};
use seigyo::{
    assignments::{
        AgentRole::{Coder, Reviewer},
        Assignments,
    },
    profiles::Registry,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub path: String,
    pub scope: String,
    pub enabled: bool,
    #[serde(rename = "pluginId")]
    pub plugin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    name: String,
    git: bool,
    source: String,
    destination: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Job {
    Discover,
    Install(Install),
    Cancel,
}

#[derive(Debug)]
pub struct Report {
    inventory: Result<Vec<Skill>, String>,
    installation: Option<Result<String, String>>,
}

impl Report {
    pub fn interrupted() -> Self {
        Self {
            inventory: Err("Skill check stopped without a result".into()),
            installation: None,
        }
    }

    #[cfg(test)]
    pub fn from_inventory_for_test(inventory: Result<Vec<Skill>, String>) -> Self {
        Self {
            inventory,
            installation: None,
        }
    }
}

pub async fn execute(job: Job, watchdog: &WatchdogHandle) -> Report {
    let installation = match job {
        Job::Install(plan) => {
            let validate =
                async |home: &Path, name: &str| inventory::validate(home, name, watchdog).await;
            Some(install::run(plan, watchdog, validate).await)
        }
        Job::Discover => None,
        Job::Cancel => unreachable!(),
    };
    Report {
        inventory: inventory::discover(watchdog).await,
        installation,
    }
}

#[derive(Debug)]
pub enum Action {
    Check,
    Report(Report),
    Cancel,
    Retry,
    Continue,
    Select,
    Move(bool),
    Scroll(bool),
    Source(bool),
    Type(String),
    Backspace,
    Confirm,
}

#[derive(Default, Debug)]
enum Screen {
    #[default]
    Closed,
    Checking,
    Failed(String),
    Choose,
    Source(Install),
    Confirm(Install),
    Installing(Install),
}

#[derive(Debug)]
struct Row {
    name: String,
    roles: &'static str,
    copies: Vec<Skill>,
}

#[derive(Default)]
pub struct Setup {
    pub choices: Choices,
    pub directory: Option<PathBuf>,
    expected_paths: BTreeMap<String, String>,
    pending_profiles: Option<(String, String)>,
    skip_all: bool,
    screen: Screen,
    rows: Vec<Row>,
    selected: usize,
    copy: usize,
    scroll: usize,
    message: String,
}

impl Setup {
    pub fn open(&self) -> bool {
        !matches!(self.screen, Screen::Closed)
    }

    pub fn needs_user_input(&self) -> bool {
        !matches!(self.screen, Screen::Closed | Screen::Checking)
    }

    pub fn check(&mut self, assignments: &Assignments) -> Option<Job> {
        if self.skip_all || self.open() {
            return None;
        }
        self.pending_profiles = None;
        self.rows = self.unresolved(assignments);
        if self.rows.is_empty() {
            return None;
        }
        self.refresh()
    }

    pub fn check_profiles(
        &mut self,
        registry: &Registry,
        coder_id: &str,
        reviewer_id: &str,
        force_reverify: bool,
    ) -> Option<Job> {
        if self.skip_all || self.open() {
            return None;
        }
        let all = collect_skills(registry, coder_id, reviewer_id);
        if all.is_empty() {
            return None;
        }
        let unresolved: Vec<Row> = all
            .iter()
            .filter(|(name, _)| !self.choices.contains_key(*name))
            .map(|(name, roles)| Row {
                name: name.clone(),
                roles,
                copies: vec![],
            })
            .collect();
        if !force_reverify && unresolved.is_empty() {
            return None;
        }
        self.pending_profiles = Some((coder_id.to_owned(), reviewer_id.to_owned()));
        self.rows = if unresolved.is_empty() {
            all.into_iter()
                .map(|(name, roles)| Row {
                    name,
                    roles,
                    copies: vec![],
                })
                .collect()
        } else {
            unresolved
        };
        self.refresh()
    }

    fn unresolved(&self, assignments: &Assignments) -> Vec<Row> {
        let names = if let Some((coder_id, reviewer_id)) = &self.pending_profiles {
            collect_skills(assignments.registry(), coder_id, reviewer_id)
        } else {
            let mut names = BTreeMap::new();
            for role in [Coder, Reviewer] {
                for name in &assignments.selected(role).0.skills {
                    names
                        .entry(name.clone())
                        .and_modify(|r| *r = "Coder + Reviewer")
                        .or_insert(if role == Coder { "Coder" } else { "Reviewer" });
                }
            }
            names
        };
        names
            .into_iter()
            .filter(|(name, _)| !self.choices.contains_key(name))
            .map(|(name, roles)| Row {
                name,
                roles,
                copies: vec![],
            })
            .collect()
    }

    fn refresh(&mut self) -> Option<Job> {
        self.screen = Screen::Checking;
        self.message.clear();
        self.scroll = 0;
        Some(Job::Discover)
    }

    fn receive(&mut self, report: Report, assignments: &Assignments) {
        if let Screen::Installing(plan) = &self.screen {
            let path = match &report.installation {
                Some(Ok(path)) => path.clone(),
                _ => plan
                    .destination
                    .join("SKILL.md")
                    .to_string_lossy()
                    .into_owned(),
            };
            self.expected_paths.insert(plan.name.clone(), path);
        }
        let mut skills = match report.inventory {
            Err(error) => {
                let error = match report.installation {
                    Some(Err(reason)) => format!("Install failed ({reason}). {error}"),
                    Some(Ok(_)) => format!("Copied the skill but could not verify it. {error}"),
                    None => error,
                };
                self.screen = Screen::Failed(error);
                return;
            }
            Ok(skills) => skills,
        };
        self.choices.retain(|name, choice| {
            let Some(path) = choice else { return true };
            if skills
                .iter()
                .any(|s| s.enabled && s.name == *name && s.path == *path)
            {
                return true;
            }
            self.expected_paths.insert(name.clone(), path.clone());
            false
        });
        self.rows = self.unresolved(assignments);
        skills.retain(|skill| self.rows.iter().any(|row| row.name == skill.name));
        if let Some(skill) = skills.iter().find(|s| {
            s.enabled
                && (!std::path::Path::new(&s.path).is_absolute()
                    || s.path.contains(['(', ')'])
                    || s.path.chars().any(char::is_control))
        }) {
            self.screen = Screen::Failed(format!(
                "Cannot address the exact path for {} in a Codex skill link.",
                skill.name
            ));
            return;
        }
        skills.sort_by(|a, b| (&a.name, &a.path).cmp(&(&b.name, &b.path)));
        skills.dedup_by(|a, b| a.name == b.name && a.path == b.path && a.enabled == b.enabled);
        for row in &mut self.rows {
            row.copies = skills
                .iter()
                .filter(|s| s.name == row.name)
                .cloned()
                .collect();
            let installing =
                matches!(&self.screen, Screen::Installing(plan) if plan.name == row.name);
            if installing && let Some(Err(error)) = &report.installation {
                self.message = format!("{}: {error}", row.name);
                continue;
            }
            let mut enabled = row.copies.iter().filter(|s| s.enabled);
            let selected = match self.expected_paths.get(&row.name) {
                Some(path) => enabled.find(|s| s.path == *path),
                None => enabled.next().filter(|_| enabled.next().is_none()),
            };
            if let Some(skill) = selected {
                self.choices
                    .insert(row.name.clone(), Some(skill.path.clone()));
            } else if installing {
                self.message = format!(
                    "{} was copied but Codex did not enable that copy. Check the destination and retry.",
                    row.name
                );
            }
        }
        self.advance();
    }

    fn advance(&mut self) {
        self.expected_paths
            .retain(|name, _| !self.choices.contains_key(name));
        self.rows
            .retain(|row| !self.choices.contains_key(&row.name));
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.copy = 0;
        self.scroll = 0;
        self.screen = if self.rows.is_empty() {
            self.pending_profiles = None;
            Screen::Closed
        } else {
            Screen::Choose
        };
    }

    pub fn update(&mut self, action: Action, assignments: &Assignments) -> Option<Job> {
        use Action::*;
        match (&mut self.screen, action) {
            (Screen::Checking | Screen::Installing(_), Report(report)) => {
                self.receive(report, assignments)
            }
            (Screen::Installing(_), _) => {}
            (Screen::Source(_) | Screen::Confirm(_), Cancel) => {
                self.screen = Screen::Choose;
                self.scroll = 0;
            }
            (_, Cancel) => {
                let checking = matches!(self.screen, Screen::Checking);
                self.screen = Screen::Closed;
                self.pending_profiles = None;
                return checking.then_some(Job::Cancel);
            }
            (Screen::Choose | Screen::Failed(_), Retry) => return self.refresh(),
            (Screen::Failed(_), Continue) => {
                self.skip_all = true;
                self.choices.clear();
                self.pending_profiles = None;
                self.screen = Screen::Closed;
            }
            (Screen::Choose, Continue) => {
                if self.rows.iter().any(|r| r.copies.iter().any(|s| s.enabled)) {
                    self.message =
                        "Choose a copy for each available skill before continuing.".into();
                } else {
                    for row in &self.rows {
                        self.choices.insert(row.name.clone(), None);
                    }
                    self.advance();
                }
            }
            (Screen::Choose, Move(down)) => {
                let count = |i: usize| {
                    self.rows[i]
                        .copies
                        .iter()
                        .filter(|s| s.enabled)
                        .count()
                        .max(1)
                };
                if down {
                    self.copy += 1;
                    if self.copy >= count(self.selected) {
                        self.selected = (self.selected + 1) % self.rows.len();
                        self.copy = 0;
                    }
                } else if self.copy > 0 {
                    self.copy -= 1;
                } else {
                    self.selected = (self.selected + self.rows.len() - 1) % self.rows.len();
                    self.copy = count(self.selected) - 1;
                }
                self.scroll = 0;
                self.message.clear();
            }
            (Screen::Choose, Select) => {
                let row = &self.rows[self.selected];
                if let Some(skill) = row.copies.iter().filter(|s| s.enabled).nth(self.copy) {
                    self.choices
                        .insert(row.name.clone(), Some(skill.path.clone()));
                    self.message.clear();
                    self.advance();
                }
            }
            (Screen::Choose, Source(git)) => {
                let row = &self.rows[self.selected];
                if !row.copies.is_empty() {
                    self.message = "Enable a disabled skill in Codex, then retry.".into();
                } else if let Some(dir) = &self.directory {
                    self.screen = Screen::Source(Install {
                        name: row.name.clone(),
                        git,
                        source: String::new(),
                        destination: dir.join(&row.name),
                    });
                    self.scroll = 0;
                    self.message.clear();
                } else {
                    self.message = "Cannot locate your home directory.".into();
                }
            }
            (Screen::Source(plan), Type(text)) => {
                plan.source.extend(text.chars().filter(|c| !c.is_control()))
            }
            (Screen::Source(plan), Backspace) => {
                plan.source.pop();
            }
            (Screen::Source(plan), Select) if !plan.source.trim().is_empty() => {
                self.screen = Screen::Confirm(plan.clone());
                self.scroll = 0;
            }
            (Screen::Confirm(plan), Confirm) => {
                let job = Job::Install(plan.clone());
                self.screen = Screen::Installing(plan.clone());
                self.message.clear();
                return Some(job);
            }
            (_, Scroll(down)) => {
                self.scroll = if down {
                    self.scroll.saturating_add(1)
                } else {
                    self.scroll.saturating_sub(1)
                }
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
#[path = "../tests/skill_tests.rs"]
mod tests;

fn collect_skills(
    registry: &Registry,
    coder_id: &str,
    reviewer_id: &str,
) -> BTreeMap<String, &'static str> {
    let mut names = BTreeMap::new();
    for (role, id) in [(Coder, coder_id), (Reviewer, reviewer_id)] {
        if let Some(profile) = registry.get(id) {
            for name in &profile.skills {
                names
                    .entry(name.clone())
                    .and_modify(|r| *r = "Coder + Reviewer")
                    .or_insert(if role == Coder { "Coder" } else { "Reviewer" });
            }
        }
    }
    names
}
