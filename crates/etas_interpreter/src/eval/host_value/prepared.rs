use super::*;
use crate::plan::host_codecs::{Codec, HostCodecs, Sequence, Slot};

impl HostCodecs {
    pub(crate) fn decode_limited(
        &self,
        value: HostValue,
        expected: TypeId,
        limits: &etas_host::StorageLimits,
    ) -> Result<InterpValue, String> {
        limits.validate().map_err(|error| error.message)?;
        limits
            .result_value_size(&value)
            .map_err(|error| error.message)?;
        self.decode(value, expected)
    }

    pub(crate) fn decode(&self, value: HostValue, expected: TypeId) -> Result<InterpValue, String> {
        if expected.0 >= self.type_count {
            return Err(format!("Host decoder for {expected:?} is missing"));
        }
        self.decode_slot(value, expected.0)
    }

    pub(in crate::eval) fn decode_ui(
        &self,
        eval: &EvalContext<'_>,
        value: HostValue,
        expected: TypeId,
    ) -> Result<InterpValue, String> {
        Decoder {
            codecs: self,
            ui: Some(eval),
        }
        .decode_slot(value, expected.0)
    }

    fn decode_slot(&self, value: HostValue, slot: Slot) -> Result<InterpValue, String> {
        Decoder {
            codecs: self,
            ui: None,
        }
        .decode_slot(value, slot)
    }
}

// Capability decoding is scoped to a trusted UI response. All other Host
// values, including model responses and Memory, still reject opaque slots.
struct Decoder<'a, 'p> {
    codecs: &'a HostCodecs,
    ui: Option<&'a EvalContext<'p>>,
}
impl std::ops::Deref for Decoder<'_, '_> {
    type Target = HostCodecs;
    fn deref(&self) -> &Self::Target {
        self.codecs
    }
}
impl Decoder<'_, '_> {
    fn decode_slot(&self, value: HostValue, slot: Slot) -> Result<InterpValue, String> {
        let op = self
            .code
            .get(slot as usize)
            .ok_or_else(|| format!("Host decoder slot {slot} is missing"))?;
        if self.json_type == Some(TypeId(slot)) {
            return host_value_to_json_interp_value(value).map_err(|error| error.message);
        }
        let value = match value {
            HostValue::Json(value) => host_json_to_host_layer(value)?,
            value => value,
        };
        match op {
            Codec::Primitive(kind) => decode_primitive_host_value(value, *kind),
            Codec::Integer => decode_integer_host_value(value),
            Codec::Opaque if self.ui.is_some() => {
                let ty = TypeId(slot);
                let dispatch = &self.ui.unwrap().plan.dispatch;
                if !matches!(
                    dispatch.type_operands().nominal_name(ty),
                    Some(
                        "std.ui.AppEndpoint"
                            | "std.ui.WakerEndpoint"
                            | "std.ui.WindowEndpoint"
                            | "std.ui.ImageEndpoint"
                            | "std.ui.FontEndpoint"
                            | "std.ui.TextLayoutEndpoint"
                    )
                ) {
                    return Err("unexpected UI endpoint type".into());
                }
                let (id, drawing) = match value {
                    HostValue::UInt(id) => (id, None),
                    HostValue::Record(mut fields)
                        if dispatch.type_operands().nominal_name(ty)
                            == Some("std.ui.TextLayoutEndpoint") =>
                    {
                        let Some((data, HostValue::Bytes(bytes))) = fields.pop() else {
                            return Err("missing layout drawing".into());
                        };
                        let [(slot, HostValue::UInt(id))] = fields.as_slice() else {
                            return Err("missing layout identity".into());
                        };
                        if slot != "slot" || data != "drawing" {
                            return Err("invalid layout endpoint".into());
                        }
                        (*id, Some(bytes))
                    }
                    _ => return Err("expected UI endpoint".into()),
                };
                Ok(InterpValue::HostHandle(
                    crate::value::HostHandleValue::ui_endpoint(
                        ty,
                        id.try_into().map_err(|_| "invalid UI endpoint")?,
                        drawing,
                    ),
                ))
            }
            Codec::Range(inner) if self.ui.is_some() => {
                let HostValue::Record(fields) = value else {
                    return Err("expected UI range".into());
                };
                let mut fields: std::collections::BTreeMap<_, _> = fields.into_iter().collect();
                if fields.remove("include_start") != Some(HostValue::Bool(true))
                    || fields.remove("include_end") != Some(HostValue::Bool(false))
                {
                    return Err("expected a half-open UI range".into());
                }
                Ok(InterpValue::Range(crate::value::RangeValue {
                    start: self
                        .decode_slot(
                            fields.remove("start").ok_or("missing UI range start")?,
                            *inner,
                        )?
                        .into(),
                    end: self
                        .decode_slot(fields.remove("end").ok_or("missing UI range end")?, *inner)?
                        .into(),
                    bounds: crate::value::RangeBounds::ClosedOpen,
                }))
            }
            Codec::Opaque => Err(format!(
                "nominal type at slot {slot} has no checked representation"
            )),
            Codec::Unsupported | Codec::Range(_) | Codec::Refined(_) => Err(format!(
                "checked type at slot {slot} has no host decoder layout"
            )),
            Codec::Sequence(kind, elem) => {
                let HostValue::List(values) = value else {
                    return Err(format!(
                        "expected host list, received {}",
                        host_value_kind(&value)
                    ));
                };
                let items = values
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| {
                        self.decode_slot(v, *elem)
                            .map_err(|e| format!("list element {i}: {e}"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(match kind {
                    Sequence::Array => InterpValue::Array(ArrayValue::new(items)),
                    Sequence::List => InterpValue::List(ListValue::new(items)),
                    Sequence::Slice => InterpValue::Slice(SliceValue::new(items)),
                    Sequence::Set => InterpValue::Set(SetValue::new(items)),
                })
            }
            Codec::Map(k, v) => match value {
                HostValue::Map(entries) => self
                    .decode_entries(entries, *k, *v)
                    .map(MapValue::new)
                    .map(InterpValue::Map),
                other => Err(format!(
                    "expected map host value, received {}",
                    host_value_kind(&other)
                )),
            },
            Codec::Tuple(elems) => {
                let HostValue::List(values) = value else {
                    return Err(format!(
                        "expected tuple host list, received {}",
                        host_value_kind(&value)
                    ));
                };
                let fields = self.elements(elems);
                if values.len() != fields.len() {
                    return Err(format!(
                        "host tuple has {} elements but checked tuple requires {}",
                        values.len(),
                        fields.len()
                    ));
                }
                values
                    .into_iter()
                    .zip(fields)
                    .enumerate()
                    .map(|(i, (v, slot))| {
                        self.decode_slot(v, *slot)
                            .map_err(|e| format!("tuple element {i}: {e}"))
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map(|vs| InterpValue::Tuple(vs.into()))
            }
            Codec::Record(fields) => match value {
                HostValue::Record(input) => {
                    record::decode_fields(input, self.fields(fields), |v, s| self.decode_slot(v, s))
                }
                other => Err(format!(
                    "expected record host value, received {}",
                    host_value_kind(&other)
                )),
            },
            Codec::Nominal(ty, repr) => self.nominal(value, *ty, *repr),
            Codec::SourceMap(index) => {
                let map = self.source_map(*index);
                if let HostValue::Map(entries) = value {
                    let layout = map
                        .layout
                        .as_ref()
                        .ok_or("source Map has no checked insertion layout")?;
                    Ok(layout.from_entries(
                        self.decode_entries(entries, map.key, map.value)?
                            .into_iter(),
                    ))
                } else {
                    self.nominal(value, map.ty, map.representation)
                }
            }
            Codec::Enum(ty, variants) => {
                let HostValue::Variant { name, fields } = value else {
                    return Err("expected an enum host variant".into());
                };
                let layout = self.variant(variants, &name).ok_or_else(|| {
                    format!("variant `{name}` is not a member of checked enum {ty:?}")
                })?;
                if fields.len() != layout.len() {
                    return Err(format!(
                        "enum variant `{name}` expects {} fields, received {}",
                        layout.len(),
                        fields.len()
                    ));
                }
                let fields = fields
                    .into_iter()
                    .zip(layout)
                    .enumerate()
                    .map(|(i, (v, s))| {
                        self.decode_slot(v, *s)
                            .map_err(|e| format!("enum variant `{name}` field {i}: {e}"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(InterpValue::Nominal {
                    ty: *ty,
                    value: InterpValue::Variant {
                        name: name.into(),
                        fields: fields.into(),
                    }
                    .into(),
                })
            }
            Codec::Option(inner) => match value {
                HostValue::Variant { name, fields } if name == "None" && fields.is_empty() => {
                    Ok(InterpValue::OptionNone)
                }
                HostValue::Variant { name, mut fields } if name == "Some" && fields.len() == 1 => {
                    self.decode_slot(fields.pop().unwrap(), *inner)
                        .map(|v| InterpValue::OptionSome(v.into()))
                }
                other => Err(format!(
                    "expected None or Some host variant, received {}",
                    host_value_kind(&other)
                )),
            },
            Codec::Result(ok, err) => match value {
                HostValue::Variant { name, mut fields }
                    if fields.len() == 1 && (name == "Ok" || name == "Err") =>
                {
                    let payload = self.decode_slot(
                        fields.pop().unwrap(),
                        if name == "Ok" { *ok } else { *err },
                    )?;
                    Ok(InterpValue::Variant {
                        name: name.into(),
                        fields: vec![payload].into(),
                    })
                }
                other => Err(format!(
                    "expected Ok or Err host variant, received {}",
                    host_value_kind(&other)
                )),
            },
            Codec::Trust(wrapper, inner) => {
                self.decode_slot(value, *inner)
                    .map(|value| InterpValue::Trust {
                        wrapper: *wrapper,
                        value: value.into(),
                    })
            }
            Codec::Alias(inner) => self.decode_slot(value, *inner),
            Codec::Message(inner) => {
                let msg = etas_host::session::message_envelope_from_host_value(value)
                    .map_err(|e| e.message)?;
                let payload = self
                    .decode_slot(msg.payload, *inner)
                    .map_err(|e| format!("message payload: {e}"))?;
                let provenance = msg
                    .provenance
                    .as_ref()
                    .map(super::super::boundary_session::provenance_from_host)
                    .transpose()
                    .map_err(|e| format!("message provenance: {e}"))?;
                Ok(InterpValue::Message(crate::value::MessageValue {
                    id: msg.id,
                    from: msg.from,
                    to: msg.to,
                    role: message_role_from_host(msg.role),
                    session: msg.session.map(|s| s.id),
                    created_at: msg.created_at,
                    payload: payload.into(),
                    provenance,
                }))
            }
        }
    }
}

impl HostCodecs {
    pub(in crate::eval) fn record_with_field(
        &self,
        ty: TypeId,
        fields: Vec<(String, HostValue)>,
        prepared_name: &str,
        prepared_value: InterpValue,
    ) -> Result<InterpValue, String> {
        let (slot, layout) = self
            .record_layout(ty.0)
            .ok_or("model response requires a checked record layout")?;
        let mut fields: std::collections::BTreeMap<_, _> = fields.into_iter().collect();
        let mut prepared = Some(prepared_value);
        let mut values = Vec::with_capacity(layout.len());
        for (name, child) in self.fields(layout) {
            let value = if name == prepared_name {
                prepared
                    .take()
                    .ok_or("duplicate prepared model response field")?
            } else {
                self.decode_slot(
                    fields
                        .remove(name)
                        .ok_or_else(|| format!("model response field {name} is missing"))?,
                    child,
                )?
            };
            values.push((name.to_owned(), value));
        }
        let record = InterpValue::Record(RecordValue::new(values));
        Ok(if slot == ty.0 {
            record
        } else {
            InterpValue::Nominal {
                ty,
                value: record.into(),
            }
        })
    }
}

impl Decoder<'_, '_> {
    fn nominal(&self, value: HostValue, ty: TypeId, repr: Slot) -> Result<InterpValue, String> {
        let mut value = value;
        if let Some(eval) = self.ui {
            let types = eval.plan.dispatch.type_operands();
            if types.nominal_name(ty) == Some("std.runtime.time.Instant") {
                let HostValue::Record(fields) = value else {
                    return Err("expected frame timestamp".into());
                };
                let mut fields: std::collections::BTreeMap<_, _> = fields.into_iter().collect();
                let (
                    Some(HostValue::UInt(0)),
                    Some(HostValue::String(domain)),
                    Some(HostValue::UInt(millis)),
                ) = (
                    fields.remove("clock"),
                    fields.remove("domain"),
                    fields.remove("millis"),
                )
                else {
                    return Err("invalid frame timestamp".into());
                };
                return eval.clock_observation_value(
                    ty,
                    etas_host::ClockObservation::Instant { domain, millis },
                );
            }
            if matches!(&value, HostValue::List(_))
                && types.applied(ty).is_some_and(|(ctor, _)| {
                    types.nominal_name(ctor) == Some("std.collections.Set")
                })
            {
                let HostValue::List(items) = value else {
                    unreachable!()
                };
                value = HostValue::Record(vec![(
                    "values".into(),
                    HostValue::Map(items.into_iter().map(|v| (v, HostValue::Unit)).collect()),
                )]);
            }
        }
        self.decode_slot(value, repr)
            .map(|value| InterpValue::Nominal {
                ty,
                value: value.into(),
            })
    }

    fn decode_entries(
        &self,
        entries: Vec<(HostValue, HostValue)>,
        key: Slot,
        value: Slot,
    ) -> Result<Vec<(InterpValue, InterpValue)>, String> {
        entries
            .into_iter()
            .enumerate()
            .map(|(i, (k, v))| {
                Ok((
                    self.decode_slot(k, key)
                        .map_err(|e| format!("map key {i}: {e}"))?,
                    self.decode_slot(v, value)
                        .map_err(|e| format!("map value {i}: {e}"))?,
                ))
            })
            .collect()
    }
}
