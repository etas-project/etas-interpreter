//! Generic operands of HIR call sites. A concrete dictionary is ready to pass
//! to a callee. An open dictionary has operands in the caller's namespace.
use crate::control::{CheckedCallBindings, GenericBindings};
use etas_frontend::CheckedProject;
use etas_hir::HirExprId;
use etas_types::TypeSubstitutionEngine;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Mutex,
};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct CallDictionaries {
    sites: HashMap<HirExprId, u32>,
    dictionaries: Vec<Dictionary>,
}

#[derive(Debug, Serialize, Deserialize)]
enum Dictionary {
    Concrete(CheckedCallBindings),
    Open {
        template: CheckedCallBindings,
        #[serde(skip)]
        last: Mutex<Option<Box<(GenericBindings, CheckedCallBindings)>>>,
    },
}

impl CallDictionaries {
    pub(super) fn lower(project: &CheckedProject) -> Result<Self, Vec<String>> {
        let types = &project.types;
        let sites: BTreeSet<_> = types
            .generic_instantiations
            .keys()
            .chain(types.checked_method_calls.keys())
            .chain(types.bound_method_values.keys())
            .copied()
            .collect();
        let mut result = Self::default();
        let mut ids = HashMap::new();
        let empty = GenericBindings::default();
        let check = empty.substitution(&project.type_store);
        for site in sites {
            let template = CheckedCallBindings::from_site(project, site);
            if template.types.is_empty()
                && template.parameters.is_empty()
                && template.rows.is_empty()
            {
                continue;
            }
            let index = if let Some(index) = ids.get(&template) {
                *index
            } else {
                let index = u32::try_from(result.dictionaries.len())
                    .map_err(|_| vec!["too many generic call dictionaries".into()])?;
                let concrete = template
                    .types
                    .iter()
                    .map(|(_, ty)| ty)
                    .chain(template.parameters.iter().map(|(_, ty)| ty))
                    .all(|ty| check.validate_closed_argument(*ty).is_ok())
                    && template
                        .rows
                        .iter()
                        .all(|(_, row)| check.validate_closed_effect_argument(row).is_ok());
                ids.insert(template.clone(), index);
                let dictionary = if concrete {
                    Dictionary::Concrete(
                        template
                            .instantiate(empty.substitution(&project.type_store))
                            .map_err(|reason| vec![reason])?,
                    )
                } else {
                    Dictionary::Open {
                        template,
                        last: Default::default(),
                    }
                };
                result.dictionaries.push(dictionary);
                index
            };
            result.sites.insert(site, index);
        }
        Ok(result)
    }

    pub(super) fn resolve<'a>(
        &self,
        site: HirExprId,
        caller: &GenericBindings,
        substitution: impl FnOnce() -> TypeSubstitutionEngine<'a>,
    ) -> Result<CheckedCallBindings, String> {
        let Some(&id) = self.sites.get(&site) else {
            return Ok(Default::default());
        };
        match self
            .dictionaries
            .get(id as usize)
            .ok_or("call refers to a missing generic dictionary")?
        {
            Dictionary::Concrete(bindings) => Ok(bindings.clone()),
            Dictionary::Open { template, last } => {
                let mut last = last.lock().unwrap();
                if let Some(hit) = last.as_deref()
                    && &hit.0 == caller
                {
                    return Ok(hit.1.clone());
                }
                let bindings = template.instantiate(substitution())?;
                *last = Some(Box::new((caller.clone(), bindings.clone())));
                Ok(bindings)
            }
        }
    }
}
