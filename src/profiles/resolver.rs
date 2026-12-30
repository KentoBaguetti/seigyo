use std::collections::{BTreeMap, HashSet};

use super::{Definition, Diagnostic, Profile, loader::Source};

pub(super) fn resolve<'a>(
    id: &str,
    source: impl Fn(&str) -> Option<&'a Source>,
    cached: impl Fn(&str) -> Option<&'a Profile>,
    profiles: &mut BTreeMap<String, Profile>,
) -> Result<(), Diagnostic> {
    let path = &source(id).expect("source to resolve").path;
    let mut chain = Vec::new();
    let mut pending = Vec::new();
    let mut seen = HashSet::new();
    let mut next = Some(id);
    while let Some(current) = next {
        if profiles.contains_key(current) || cached(current).is_some() {
            break;
        }
        chain.push(current);
        let problem = |message: &str| Diagnostic {
            path: path.clone(),
            chain: chain.iter().map(|s| s.to_string()).collect(),
            message: message.into(),
        };
        if !seen.insert(current) {
            return Err(problem("inheritance cycle"));
        }
        let source = source(current).ok_or_else(|| problem("missing parent"))?;
        let local = source
            .definition
            .as_ref()
            .map_err(|message| problem(message))?;
        pending.push((current, &source.path, local));
        next = local.extends.as_deref();
    }

    for (current, source_path, local) in pending.into_iter().rev() {
        let parent = local.extends.as_ref().map(|id| {
            profiles
                .get(id)
                .or_else(|| cached(id))
                .expect("resolved parent")
        });
        let inherited = parent.map_or(0, |p| p.instructions.len());
        let separator = if inherited > 0 && !local.instructions.is_empty() {
            2
        } else {
            0
        };
        if inherited + separator + local.instructions.len() > super::MAX_INSTRUCTION_BYTES {
            return Err(Diagnostic {
                path: path.clone(),
                chain: chain
                    .iter()
                    .take_while(|name| **name != current)
                    .copied()
                    .chain([current])
                    .map(str::to_owned)
                    .collect(),
                message: format!(
                    "resolved instructions exceed {} bytes",
                    super::MAX_INSTRUCTION_BYTES
                ),
            });
        }
        let (instructions, skills) = inherit(parent, local);
        profiles.insert(
            current.into(),
            Profile {
                id: current.into(),
                path: source_path.clone(),
                local: local.clone(),
                instructions,
                skills,
            },
        );
    }
    Ok(())
}

fn inherit(parent: Option<&Profile>, local: &Definition) -> (String, Vec<String>) {
    let instructions = parent
        .map(|profile| profile.instructions.as_str())
        .into_iter()
        .chain([local.instructions.as_str()])
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut seen = HashSet::new();
    let skills = parent
        .into_iter()
        .flat_map(|profile| &profile.skills)
        .chain(&local.skills)
        .filter(|name| seen.insert(name.as_str()))
        .cloned()
        .collect();
    (instructions, skills)
}
