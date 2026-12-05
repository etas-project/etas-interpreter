//! Serializable monitor factories. Loading consumes their neutral execution
//! rules and canonical type descriptors, never TypeStore or EffectFacts.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Image {
    target: Option<CodeFingerprint>,
    scopes: Vec<Scope>,
    labels: BTreeMap<etas_effects::Effect, CanonicalEffect>,
}
#[derive(Serialize, Deserialize)]
struct Scope {
    item: HirItemId,
    span: etas_core::Span,
    revision: RevisionKey,
    plans: Vec<Plan>,
    applications: Vec<etas_frontend::ResidualApplicationImage>,
    approval_target: Option<etas_code::descriptor::EffectTargetInfo>,
}
#[derive(Serialize, Deserialize)]
struct Plan {
    checked: etas_frontend::ResidualPlanImage,
    scope: SemanticScopeId,
    activation: ActivationSiteId,
    bound: CodeFingerprint,
}
impl Image {
    fn capture(prepared: &PreparedResidualPlans) -> Result<Self, String> {
        let scopes = prepared
            .scopes
            .values()
            .map(|scope| {
                Ok(Scope {
                    item: scope.item,
                    span: scope.span,
                    revision: scope.revision,
                    plans: scope
                        .plans
                        .iter()
                        .map(|plan| {
                            Ok(Plan {
                                checked: plan
                                    .checked
                                    .execution_image()
                                    .ok_or("monitor has no portable execution rules")?,
                                scope: plan.scope,
                                activation: plan.activation,
                                bound: plan.bound,
                            })
                        })
                        .collect::<Result<_, String>>()?,
                    applications: scope
                        .applications
                        .iter()
                        .map(|application| {
                            etas_frontend::ResidualApplicationImage::capture(&application.checked)
                        })
                        .collect(),
                    approval_target: scope.approval_target.clone(),
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self {
            target: prepared.target,
            labels: prepared.labels.clone(),
            scopes,
        })
    }
    fn restore(self) -> Result<PreparedResidualPlans, String> {
        let target = interpreter_residual_capabilities();
        if !self.scopes.is_empty() && self.target != Some(target.fingerprint()) {
            return Err("monitor image was built for another execution ABI".into());
        }
        let scopes =
            self.scopes
                .into_iter()
                .map(|scope| {
                    let plans = scope
                        .plans
                        .into_iter()
                        .map(|plan| {
                            Ok(PreparedTracePlan {
                                checked: Arc::new(
                                    plan.checked
                                        .restore(&target)
                                        .ok_or("monitor execution image is inconsistent")?,
                                ),
                                scope: plan.scope,
                                activation: plan.activation,
                                bound: plan.bound,
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()?;
                    let owner = plans
                        .first()
                        .and_then(|plan| plan.checked.plan().obligations().iter().next())
                        .ok_or("monitor scope has no compiled obligations")?
                        .identity()
                        .owner;
                    let applications = scope
                        .applications
                        .into_iter()
                        .map(|image| {
                            let checked = Arc::new(image.bind(owner, Default::default()).map_err(
                                |error| format!("monitor application image: {error:?}"),
                            )?);
                            let scopes =
                                plans
                                    .iter()
                                    .map(|plan| {
                                        plan.checked.plan().specialize_scope(
                    plan.scope, plan.activation, &checked.bindings, &checked.type_descriptors,
                    crate::control::residual::ResidualStateLimits::default().max_components,
                ).map_err(|error| format!("monitor application layout: {error:?}"))
                                    })
                                    .collect::<Result<_, _>>()?;
                            Ok(Arc::new(PreparedResidualApplication { checked, scopes }))
                        })
                        .collect::<Result<_, String>>()?;
                    Ok((
                        scope.item,
                        Arc::new(PreparedResidualScope {
                            owner: Default::default(),
                            span: scope.span,
                            item: scope.item,
                            revision: scope.revision,
                            plans,
                            applications,
                            approval_target: scope.approval_target,
                        }),
                    ))
                })
                .collect::<Result<_, String>>()?;
        Ok(PreparedResidualPlans {
            target: self.target,
            labels: self.labels,
            scopes,
        })
    }
}
impl Serialize for PreparedResidualPlans {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let image = Image::capture(self).map_err(serde::ser::Error::custom)?;
        let mut bytes = Vec::new();
        ciborium::ser::into_writer(&image, &mut bytes).map_err(serde::ser::Error::custom)?;
        bytes.serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for PreparedResidualPlans {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        let image: Image =
            ciborium::de::from_reader(bytes.as_slice()).map_err(serde::de::Error::custom)?;
        image.restore().map_err(serde::de::Error::custom)
    }
}
