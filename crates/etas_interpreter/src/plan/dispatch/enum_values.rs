//! Value representation and generic operands selected for HIR enum constructors.
use super::StdEnumConstructor;
use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, ResolveResult, SymbolDef, SymbolId};
use etas_types::{FlowType, SymbolTypeFact, Type, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::Range;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum Representation {
    Nominal,
    Option,
    Result,
    Json,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Instance {
    pub owner: TypeId,
    pub representation: Representation,
    arguments: Range<u32>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum Reference {
    Value(TypeId),
    Callable(TypeId),
}

#[derive(Debug, Serialize, Deserialize)]
struct Constructor {
    tag: StdEnumConstructor,
    signature: Option<Box<VariantCallable>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct VariantCallable {
    pub flow: FlowType,
    pub bounds: crate::plan::type_operands::BoundProof,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct EnumValues {
    constructors: etas_hir::ImageMap<SymbolId, Constructor>,
    named: etas_hir::ImageMap<SymbolId, (TypeId, Box<[String]>)>,
    instances: etas_hir::ImageMap<TypeId, Instance>,
    parameters: etas_hir::ImageMap<TypeId, Box<[String]>>,
    arguments: Vec<TypeId>,
    references: etas_hir::ImageMap<HirExprId, Reference>,
}

impl EnumValues {
    pub(super) fn lower(
        project: &CheckedProject,
        mut tags: HashMap<SymbolId, StdEnumConstructor>,
        operands: &crate::plan::type_operands::TypeOperands,
    ) -> Result<Self, String> {
        let mut named = HashMap::new();
        for symbol in project.symbols.iter() {
            if matches!(
                symbol.def,
                SymbolDef::EnumVariant { .. }
                    | SymbolDef::ExternalEnumVariant { .. }
                    | SymbolDef::ImportAlias {
                        origin: etas_hir::ImportAliasOrigin::StdEnumVariant { .. },
                        ..
                    }
            ) && let Some((owner, _, variant)) =
                project.types.enum_constructor(&project.type_store, symbol)
            {
                if let Some(names) = &variant.field_names {
                    named.insert(symbol.id, (owner, names.clone().into_boxed_slice()));
                }
                tags.insert(
                    symbol.id,
                    StdEnumConstructor {
                        name: variant.name.clone(),
                        arity: variant.fields.len(),
                    },
                );
            }
        }
        let mut constructors = tags
            .into_iter()
            .map(|(symbol, tag)| {
                let signature = match project.types.symbol_types.get(&symbol) {
                    Some(SymbolTypeFact::Flow { signature }) => Some(Box::new(VariantCallable {
                        flow: FlowType {
                            input: signature.params.clone(),
                            output: signature.output,
                            effects: signature.effects.clone(),
                        },
                        bounds: crate::plan::type_operands::BoundProof::recipe(
                            &signature.generic_params,
                        ),
                    })),
                    _ => None,
                };
                (symbol, Constructor { tag, signature })
            })
            .collect::<HashMap<_, _>>();

        let known = &project.types.known_std_types;
        let mut arguments = Vec::new();
        let mut instances = HashMap::new();
        for (ty, data) in project.type_store.iter() {
            let start = arguments.len() as u32;
            let (owner, repr) = match data {
                Type::Option(inner) if known.option_enum.is_some() => {
                    arguments.push(*inner);
                    (known.option_enum.unwrap(), Representation::Option)
                }
                Type::Result { ok, err } if known.result_enum.is_some() => {
                    arguments.extend([*ok, *err]);
                    (known.result_enum.unwrap(), Representation::Result)
                }
                Type::Applied { constructor, args }
                    if matches!(
                        project.type_store.get(TypeId(constructor.0)),
                        Some(Type::Enum(_))
                    ) =>
                {
                    arguments.extend_from_slice(args);
                    (TypeId(constructor.0), Representation::Nominal)
                }
                Type::Enum(_) => (ty, Representation::Nominal),
                _ => continue,
            };
            instances.insert(
                ty,
                Instance {
                    owner,
                    representation: if known.json_value == Some(ty) {
                        Representation::Json
                    } else {
                        repr
                    },
                    arguments: start..arguments.len() as u32,
                },
            );
        }
        let parameters: HashMap<_, _> = project
            .types
            .enum_layouts
            .iter()
            .map(|(&owner, layout)| (owner, layout.type_params.clone().into_boxed_slice()))
            .collect();
        let specs = std::cell::OnceCell::new();
        for (&symbol, constructor) in &mut constructors {
            let Some(callable) = &mut constructor.signature else {
                continue;
            };
            if callable.bounds.is_empty() {
                continue;
            }
            let Some(SymbolTypeFact::Flow { signature }) = project.types.symbol_types.get(&symbol)
            else {
                continue;
            };
            let Some(owner) = instances
                .get(&callable.flow.output)
                .map(|instance| instance.owner)
            else {
                return Err("enum bound dictionary has no checked result owner".into());
            };
            for instance in instances
                .values()
                .filter(|instance| instance.owner == owner)
            {
                let args =
                    &arguments[instance.arguments.start as usize..instance.arguments.end as usize];
                if args.len() != signature.generic_params.len()
                    || !args.iter().all(|&ty| operands.closed(ty))
                {
                    continue;
                }
                let bindings = crate::control::GenericBindings {
                    types: signature
                        .generic_params
                        .iter()
                        .zip(args)
                        .map(|(parameter, &ty)| (parameter.name.clone(), ty))
                        .collect(),
                    parameters: signature
                        .generic_params
                        .iter()
                        .zip(args)
                        .map(|(parameter, &ty)| (parameter.subject, ty))
                        .collect(),
                    ..Default::default()
                };
                callable.bounds.admit(
                    project,
                    &signature.generic_params,
                    &bindings,
                    operands,
                    &specs,
                    project
                        .symbols
                        .get(symbol)
                        .expect("enum constructor symbol")
                        .definition_span,
                )?;
            }
        }
        let references: HashMap<_, _> = project
            .types
            .expr_types
            .iter()
            .filter_map(|(&expr, &ty)| {
                let HirExpr::Path(path) = project.hir.exprs.get(expr)? else {
                    return None;
                };
                let ResolveResult::Resolved(symbol) = path.resolution else {
                    return None;
                };
                if !constructors.contains_key(&symbol) {
                    return None;
                }
                Some((
                    expr,
                    match project.type_store.get(ty)? {
                        Type::Function(signature) => Reference::Callable(signature.output),
                        _ => Reference::Value(ty),
                    },
                ))
            })
            .collect();
        Ok(Self {
            constructors: constructors.into(),
            named: named.into(),
            instances: instances.into(),
            parameters: parameters.into(),
            arguments,
            references: references.into(),
        })
    }

    pub(crate) fn constructor(&self, symbol: SymbolId) -> Option<&StdEnumConstructor> {
        self.constructors.get(&symbol).map(|value| &value.tag)
    }

    pub(crate) fn output(&self, symbol: SymbolId) -> Option<TypeId> {
        Some(self.signature(symbol)?.flow.output)
    }

    pub(crate) fn signature(&self, symbol: SymbolId) -> Option<&VariantCallable> {
        self.constructors.get(&symbol)?.signature.as_deref()
    }

    pub(crate) fn named_fields(&self, symbol: SymbolId) -> Option<(TypeId, &[String])> {
        let (owner, names) = self.named.get(&symbol)?;
        Some((*owner, names))
    }

    pub(crate) fn instance(&self, ty: TypeId) -> Option<&Instance> {
        self.instances.get(&ty)
    }

    pub(crate) fn bindings(&self, instance: &Instance) -> Option<(&[String], &[TypeId])> {
        let params = self.parameters.get(&instance.owner)?;
        let args =
            &self.arguments[instance.arguments.start as usize..instance.arguments.end as usize];
        Some((params, args))
    }

    pub(crate) fn reference(&self, expr: HirExprId) -> Option<Reference> {
        self.references.get(&expr).copied()
    }
}
