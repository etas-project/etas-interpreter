use crate::value::{CodeMetadataPayload, CodeMetadataValue, InterpValue as V, RecordValue};
use etas_types::{Type, TypeId, TypeStore, facts::symbols::KnownCodeTypes};

pub(super) struct Projector<'a> {
    pub codecs: &'a crate::plan::host_codecs::HostCodecs,
    pub operands: &'a crate::plan::type_operands::TypeOperands,
    pub known: &'a KnownCodeTypes,
}

impl<'a> Projector<'a> {
    pub(super) fn new(dispatch: &'a crate::plan::IntrinsicDispatchTable) -> Self {
        Self {
            codecs: dispatch.host_codecs(),
            operands: dispatch.type_operands(),
            known: &dispatch.known_types().code,
        }
    }
    pub(super) fn fields(&self, ty: TypeId) -> Result<etas_types::RecordType, String> {
        Ok(etas_types::RecordType {
            fields: self
                .codecs
                .record_fields(ty)?
                .into_iter()
                .map(|(name, ty)| etas_types::FieldType {
                    name: name.to_owned(),
                    ty,
                })
                .collect(),
        })
    }
    pub fn field(&self, ty: TypeId, name: &str) -> Result<TypeId, String> {
        self.codecs
            .field_type(ty, name)
            .ok_or_else(|| format!("compiler projection is missing lowered field `{name}`"))
    }
    pub fn optional_field(&self, ty: TypeId, name: &str) -> Result<Option<TypeId>, String> {
        Ok(self.codecs.field_type(ty, name))
    }
    pub fn array_element(&self, ty: TypeId) -> Result<TypeId, String> {
        self.operands
            .single(ty, crate::plan::type_operands::ValueKind::Array)
            .ok_or_else(|| "compiler projection requires a lowered Array layout".into())
    }
    pub fn option(&self, ty: TypeId) -> Result<TypeId, String> {
        self.operands
            .option(ty)
            .map(|(item, _)| item)
            .ok_or_else(|| "compiler projection requires a lowered Option layout".into())
    }
    fn source_option_element(&self, ty: TypeId) -> Result<Option<TypeId>, String> {
        Ok(self
            .operands
            .option(ty)
            .and_then(|(element, source)| source.then_some(element)))
    }
    pub fn optional_value(&self, ty: TypeId, value: Option<V>) -> Result<V, String> {
        let element = self.option(ty)?;
        let value = value
            .map(|value| self.normalize(element, value))
            .transpose()?;
        if self.source_option_element(ty)?.is_none() {
            return Ok(optional(value));
        }
        let (name, fields) = match value {
            Some(value) => ("Some", vec![value]),
            None => ("None", Vec::new()),
        };
        Ok(V::Nominal {
            ty,
            value: V::Variant {
                name: name.into(),
                fields: fields.into(),
            }
            .into(),
        })
    }
    fn normalize(&self, ty: TypeId, value: V) -> Result<V, String> {
        if self.source_option_element(ty)?.is_some() {
            return match value {
                V::OptionNone => self.optional_value(ty, None),
                V::OptionSome(value) => self.optional_value(ty, Some(value.into_value())),
                value @ V::Nominal { ty: actual, .. } if actual == ty => Ok(value),
                _ => Err("compiler optional data differs from its lowered source enum".into()),
            };
        }
        use crate::plan::type_operands::ValueKind;
        match (self.operands.kind(ty), value) {
            (Some(ValueKind::Array), V::Array(values)) => {
                let element = self.array_element(ty)?;
                values
                    .borrow()
                    .iter()
                    .cloned()
                    .map(|value| self.normalize(element, value))
                    .collect::<Result<Vec<_>, _>>()
                    .map(|values| V::Array(values.into()))
            }
            (Some(ValueKind::Tuple), V::Tuple(values)) => {
                let elements = self.tuple_elements(ty)?;
                if elements.len() != values.len() {
                    return Err("compiler tuple differs from its lowered arity".into());
                }
                elements
                    .iter()
                    .zip(values.iter())
                    .map(|(ty, value)| self.normalize(*ty, value.clone()))
                    .collect::<Result<Vec<_>, _>>()
                    .map(|values| V::Tuple(values.into()))
            }
            (_, value) => Ok(value),
        }
    }
    pub fn record(&self, ty: TypeId, mut fields: Vec<(&str, V)>) -> Result<V, String> {
        let expected = self.codecs.record_fields(ty)?;
        if expected.len() != fields.len()
            || expected
                .iter()
                .any(|(name, _)| !fields.iter().any(|(actual, _)| name == actual))
        {
            return Err("compiler projection fields differ from the lowered ABI".into());
        }
        for (name, ty) in expected {
            let (_, value) = fields
                .iter_mut()
                .find(|(actual, _)| *actual == name)
                .unwrap();
            *value = self.normalize(ty, value.clone())?;
            self.validate_data_value(ty, value)?;
        }
        let value = V::Record(RecordValue::new(
            fields
                .into_iter()
                .map(|(name, value)| (name.into(), value))
                .collect(),
        ));
        Ok(
            if self.operands.is_nominal(ty) || self.operands.applied(ty).is_some() {
                V::Nominal {
                    ty,
                    value: value.into(),
                }
            } else {
                value
            },
        )
    }
    pub fn metadata(&self, ty: TypeId, payload: CodeMetadataPayload) -> Result<V, String> {
        match payload {
            CodeMetadataPayload::Definition(value) if self.is_record_data(ty) => {
                super::identity::definition(self, ty, &value)
            }
            CodeMetadataPayload::Callable(value) if self.operands.is_enum(ty) => {
                super::identity::callable(self, ty, &value)
            }
            CodeMetadataPayload::GenericOwner(value) if self.operands.is_enum(ty) => {
                super::identity::generic_owner(self, ty, &value)
            }
            CodeMetadataPayload::Agent(value) if self.is_record_data(ty) => self.record(
                ty,
                vec![(
                    "definition",
                    super::identity::definition(self, self.field(ty, "definition")?, &value)?,
                )],
            ),
            CodeMetadataPayload::Type { graph, root } if self.operands.is_enum(ty) => {
                super::description::Description::new(self, &graph).type_info(ty, root)
            }
            CodeMetadataPayload::EffectRow { graph, root } if self.is_record_data(ty) => {
                super::description::Description::new(self, &graph).row(ty, root, false)
            }
            CodeMetadataPayload::Actions { graph, root } if self.is_record_data(ty) => {
                super::description::Description::new(self, &graph).row(ty, root, true)
            }
            CodeMetadataPayload::Trace { graph, root } if self.is_record_data(ty) => {
                super::description::Description::new(self, &graph).trace_summary(ty, root)
            }
            CodeMetadataPayload::TraceConstraint { graph, value } if self.is_record_data(ty) => {
                super::description::Description::new(self, &graph).constraint(ty, &value)
            }
            CodeMetadataPayload::TraceWitness(value) if self.is_record_data(ty) => {
                super::description::witness(self, ty, &value)
            }
            CodeMetadataPayload::Detail(value) if self.operands.is_enum(ty) => {
                super::description::detail(self, ty, &value)
            }
            CodeMetadataPayload::StaticValue(value) if self.operands.is_enum(ty) => {
                super::description::annotation_value(self, ty, &value)
            }
            CodeMetadataPayload::Determinism(value) if self.operands.is_enum(ty) => self.variant(
                ty,
                match value {
                    etas_code::descriptor::DeterminismInfo::Deterministic => "Deterministic",
                    etas_code::descriptor::DeterminismInfo::RuntimeMediated => "RuntimeMediated",
                    etas_code::descriptor::DeterminismInfo::NonDeterministic => "NonDeterministic",
                },
                Vec::new(),
            ),
            payload => CodeMetadataValue::new(self.known, ty, payload).map(V::CodeMetadata),
        }
    }

    fn is_record_data(&self, ty: TypeId) -> bool {
        self.codecs.record_layout(ty.0).is_some()
    }
    pub fn optional_metadata(
        &self,
        ty: TypeId,
        payload: Option<CodeMetadataPayload>,
    ) -> Result<V, String> {
        let item = self.option(ty)?;
        let value = payload
            .map(|payload| self.metadata(item, payload))
            .transpose()?;
        self.optional_value(ty, value)
    }

    pub fn variant_layout(
        &self,
        ty: TypeId,
        name: &str,
    ) -> Result<etas_types::EnumVariantLayoutFact, String> {
        let layout = self
            .codecs
            .enum_variant(ty, name)
            .ok_or_else(|| format!("compiler projection has no lowered enum variant `{name}`"))?;
        let fields = layout
            .fields
            .iter()
            .map(|&slot| {
                (slot < self.codecs.type_count)
                    .then_some(TypeId(slot))
                    .ok_or_else(|| "enum payload has no materialized type operand".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(etas_types::EnumVariantLayoutFact {
            name: name.to_owned(),
            fields,
            field_names: layout
                .names()
                .map(|names| names.map(str::to_owned).collect()),
        })
    }
    pub fn variant_payload(&self, ty: TypeId, name: &str) -> Result<TypeId, String> {
        match self.variant_layout(ty, name)?.fields.as_slice() {
            [field] => Ok(*field),
            _ => Err("compiler enum projection requires one lowered payload field".into()),
        }
    }
    pub fn tuple_elements(&self, ty: TypeId) -> Result<Vec<TypeId>, String> {
        self.operands
            .tuple(ty)
            .map(|types| types.iter().copied().map(TypeId).collect())
            .ok_or_else(|| "compiler projection requires a lowered tuple layout".into())
    }
    pub fn variant(&self, ty: TypeId, name: &str, mut fields: Vec<V>) -> Result<V, String> {
        let variant = self.variant_layout(ty, name)?;
        if variant.fields.len() != fields.len() {
            return Err("compiler enum projection differs from its checked payload arity".into());
        }
        for (ty, value) in variant.fields.iter().zip(&mut fields) {
            *value = self.normalize(*ty, value.clone())?;
            self.validate_data_value(*ty, value)?;
        }
        Ok(V::Nominal {
            ty,
            value: V::Variant {
                name: name.into(),
                fields: fields.into(),
            }
            .into(),
        })
    }

    pub fn variant_field(&self, ty: TypeId, variant: &str, name: &str) -> Result<TypeId, String> {
        let layout = self.variant_layout(ty, variant)?;
        layout
            .field_names
            .as_ref()
            .and_then(|names| {
                names
                    .iter()
                    .zip(&layout.fields)
                    .find(|(field, _)| *field == name)
            })
            .map(|(_, ty)| *ty)
            .ok_or_else(|| format!("compiler enum projection has no checked field `{name}`"))
    }

    pub fn named_variant(
        &self,
        ty: TypeId,
        variant: &str,
        fields: Vec<(&str, V)>,
    ) -> Result<V, String> {
        let layout = self.variant_layout(ty, variant)?;
        let names = layout
            .field_names
            .as_ref()
            .ok_or("compiler enum projection has no named layout")?;
        if fields.len() != names.len() {
            return Err("compiler enum fields differ from its checked ABI".into());
        }
        let values = names
            .iter()
            .map(|name| {
                fields
                    .iter()
                    .find(|(field, _)| *field == name)
                    .map(|(_, value)| value.clone())
                    .ok_or_else(|| {
                        format!("compiler enum projection is missing checked field `{name}`")
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.variant(ty, variant, values)
    }

    fn validate_data_value(&self, ty: TypeId, value: &V) -> Result<(), String> {
        use crate::plan::host_codecs::{Codec, Sequence};
        use etas_types::PrimitiveType as P;
        let mut pending = vec![(ty.0, value.clone())];
        while let Some((slot, value)) = pending.pop() {
            match (self.codecs.code.get(slot as usize), value) {
                (Some(Codec::Primitive(P::String)), V::String(_))
                | (Some(Codec::Primitive(P::Bool)), V::Bool(_)) => (),
                (Some(Codec::Primitive(P::Char)), V::String(value))
                    if value.chars().count() == 1 =>
                {
                    ()
                }
                (Some(Codec::Primitive(expected)), V::Number(value))
                    if value.primitive() == *expected =>
                {
                    ()
                }
                (_, V::CodeMetadata(value))
                    if self.operands.is_nominal(TypeId(slot)) && value.ty() == TypeId(slot) =>
                {
                    ()
                }
                (Some(Codec::Opaque), V::AgentDefinition(value)) if value.ty() == TypeId(slot) => {
                    ()
                }
                (Some(Codec::Opaque), V::CallableDefinition(value))
                    if value.ty() == TypeId(slot) =>
                {
                    ()
                }
                (Some(Codec::Opaque), V::SyntaxBlock(value)) if value.ty() == TypeId(slot) => (),
                (Some(Codec::Enum(owner, variants)), V::Nominal { ty, value }) if *owner == ty => {
                    let V::Variant { name, fields } = value.as_ref() else {
                        return Err("compiler enum has no constructor payload".into());
                    };
                    let layout = self
                        .codecs
                        .variant(variants, name)
                        .ok_or("compiler enum constructor differs from its lowered ABI")?;
                    if layout.len() != fields.len() {
                        return Err("compiler enum payload differs from its lowered arity".into());
                    }
                    pending.extend(layout.iter().copied().zip(fields.iter().cloned()));
                }
                (Some(Codec::Nominal(owner, repr)), V::Nominal { ty, value }) if *owner == ty => {
                    pending.push((*repr, value.into_value()))
                }
                (Some(Codec::Alias(repr)), value) => pending.push((*repr, value)),
                (Some(Codec::Record(layout)), V::Record(value)) => {
                    if layout.len() != value.borrow().len() {
                        return Err("compiler record differs from its lowered arity".into());
                    }
                    for (name, ty) in self.codecs.fields(layout) {
                        pending.push((
                            ty,
                            value
                                .get(name)
                                .ok_or("compiler record is missing a lowered field")?,
                        ));
                    }
                }
                (Some(Codec::Sequence(Sequence::Array, element)), V::Array(values)) => pending
                    .extend(
                        values
                            .borrow()
                            .iter()
                            .cloned()
                            .map(|value| (*element, value)),
                    ),
                (Some(Codec::Sequence(Sequence::List, element)), V::List(values)) => {
                    pending.extend(values.iter().cloned().map(|value| (*element, value)))
                }
                (Some(Codec::Tuple(elements)), V::Tuple(values))
                    if elements.len() == values.len() =>
                {
                    pending.extend(
                        self.codecs
                            .elements(elements)
                            .iter()
                            .copied()
                            .zip(values.iter().cloned()),
                    )
                }
                (Some(Codec::Option(_)), V::OptionNone) => (),
                (Some(Codec::Option(element)), V::OptionSome(value)) => {
                    pending.push((*element, value.into_value()))
                }
                _ => return Err("compiler data value differs from its lowered ABI".into()),
            }
        }
        Ok(())
    }
}

pub(super) fn optional(value: Option<V>) -> V {
    value
        .map(|value| V::OptionSome(value.into()))
        .unwrap_or(V::OptionNone)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compiler_record_projection_rejects_wrong_primitive_and_nominal_fields() {
        let mut types = etas_types::TypeInterner::new();
        let boolean = types.primitive(etas_types::PrimitiveType::Bool);
        let record = types.intern(Type::Record(etas_types::RecordType {
            fields: vec![etas_types::FieldType {
                name: "valid".into(),
                ty: boolean,
            }],
        }));
        let nominal = types.intern(Type::Nominal(etas_types::NominalTypeRef {
            read_only_erased_view: false,
            name: "test.Report".into(),
            params: Vec::new(),
            representation: Some(record),
        }));
        let known = KnownCodeTypes::default();
        let codecs = crate::plan::host_codecs::HostCodecs::from_store(types.store());
        let operands = crate::plan::type_operands::TypeOperands::lower(
            types.store(),
            &Default::default(),
            false,
            |_| false,
        );
        let project = Projector {
            codecs: &codecs,
            operands: &operands,
            known: &known,
        };
        assert!(
            project
                .record(nominal, vec![("valid", V::Bool(true))])
                .is_ok()
        );
        assert!(
            project
                .record(nominal, vec![("valid", V::String("true".into()))])
                .is_err()
        );
        assert!(
            project
                .record(record, vec![("valid", V::Bool(true))])
                .is_ok()
        );
    }
}
