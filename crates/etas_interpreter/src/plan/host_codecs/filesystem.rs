//! Filesystem authority selectors are linked type IDs. Only preparation
//! inspects declarations to establish which IDs can name a region.
use etas_frontend::{CheckedProject, StandardLibraryMode};
use etas_hir::HirItem;
use etas_types::{Type, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct FilesystemLayouts {
    pub mode: Option<TypeId>,
    pub read_limit_error: Option<TypeId>,
    pub list_limit_error: Option<TypeId>,
    pub io_error: Option<TypeId>,
    paths: HashMap<TypeId, TypeId>,
    streams: HashMap<TypeId, TypeId>,
    regions: HashMap<TypeId, RegionOperand>,
}

#[derive(Debug, Serialize, Deserialize)]
enum RegionOperand {
    Nominal(Box<str>),
    Parameter(Box<str>),
}

impl FilesystemLayouts {
    pub(super) fn lower(project: &CheckedProject) -> Self {
        let known = &project.types.known_std_types;
        let support = |name| crate::eval::resolve_std_type(project, &["std", "fs", name]);
        let source_values = project.hir.source_standard_types;
        let path = match project.compile_options.standard_library_mode {
            StandardLibraryMode::Artifact => support("WorkspacePath"),
            StandardLibraryMode::SourceBootstrap => workspace_path_constructor(project),
            StandardLibraryMode::Consumer => {
                known.runtime_type(etas_std::RuntimeTypeRole::WorkspacePath)
            }
        };
        let stream = source_values.then(|| support("FileStream")).flatten();
        let mut layouts = Self {
            mode: source_values.then(|| support("FileMode")).flatten(),
            read_limit_error: if source_values {
                support("ReadLimitError")
            } else {
                known.file_read_limit_error
            },
            list_limit_error: if source_values {
                support("ListLimitError")
            } else {
                known.directory_list_limit_error
            },
            io_error: if source_values {
                crate::eval::resolve_std_type(project, &["std", "io", "IOError"])
            } else {
                known.filesystem_io_error
            },
            ..Default::default()
        };
        if path.is_none() && stream.is_none() {
            return layouts;
        }
        for (ty, shape) in project.type_store.iter() {
            match shape {
                Type::Applied { constructor, args } => {
                    let [region] = args.as_slice() else {
                        continue;
                    };
                    let owner = Some(TypeId(constructor.0));
                    if path == owner {
                        layouts.paths.insert(ty, *region);
                    } else if stream == owner {
                        layouts.streams.insert(ty, *region);
                    }
                }
                _ => {}
            }
        }
        // Source actions carry closed selectors. The only nominal identities
        // they can use successfully are the regions of linked paths or streams.
        if source_values {
            for &region in layouts.paths.values().chain(layouts.streams.values()) {
                if let Some(Type::Nominal(nominal)) = project.type_store.get(region) {
                    layouts
                        .regions
                        .entry(region)
                        .or_insert_with(|| RegionOperand::Nominal(nominal.name.as_str().into()));
                }
            }
        } else {
            for (ty, shape) in project.type_store.iter() {
                let operand = match shape {
                    Type::Nominal(nominal) => RegionOperand::Nominal(nominal.name.as_str().into()),
                    // Legacy path construction can pass an open region operand.
                    Type::Named(named) => RegionOperand::Parameter(named.name.as_str().into()),
                    _ => continue,
                };
                layouts.regions.insert(ty, operand);
            }
        }
        layouts
    }

    pub(crate) fn path_region(&self, ty: TypeId) -> Option<TypeId> {
        self.paths.get(&ty).copied()
    }

    pub(crate) fn stream_region(&self, ty: TypeId) -> Option<TypeId> {
        self.streams.get(&ty).copied()
    }

    pub(crate) fn region_name<'a>(
        &'a self,
        mut ty: TypeId,
        bindings: &HashMap<String, TypeId>,
    ) -> Result<&'a str, String> {
        let mut remaining = bindings.len() + 1;
        while remaining != 0 {
            match self.regions.get(&ty) {
                Some(RegionOperand::Nominal(name)) => return Ok(name),
                Some(RegionOperand::Parameter(name)) => {
                    ty = *bindings.get(name.as_ref()).ok_or_else(|| {
                        format!("workspace region type parameter `{name}` has no runtime checked binding")
                    })?;
                }
                None => {
                    return Err(
                        "WorkspacePath<R> region argument is not a canonical nominal type".into(),
                    );
                }
            }
            remaining -= 1;
        }
        Err("workspace region type binding contains a cycle".into())
    }
}

fn workspace_path_constructor(project: &CheckedProject) -> Option<TypeId> {
    let region = project.hir.items.iter().find_map(|(_, item)| {
        let HirItem::Spec(spec) = item else {
            return None;
        };
        let symbol = project.symbols.get(spec.symbol)?;
        let module = project
            .hir
            .modules_arena
            .get(symbol.defining_module)?
            .name
            .as_ref()?;
        (symbol.name.rsplit('.').next() == Some("Region")
            && module
                .segments
                .iter()
                .map(|segment| segment.name.as_str())
                .eq(["std", "fs"]))
        .then_some(spec)
    })?;
    project.hir.items.iter().find_map(|(_, item)| {
        let HirItem::Type(declaration) = item else {
            return None;
        };
        let symbol = project.symbols.get(declaration.symbol)?;
        let module = project.hir.modules_arena.get(symbol.defining_module)?;
        if symbol.name.rsplit('.').next()? != "WorkspacePath"
            || !module
                .name
                .as_ref()?
                .segments
                .iter()
                .map(|segment| segment.name.as_str())
                .eq(["std", "fs"])
        {
            return None;
        }
        let [parameter] = declaration.type_params.as_slice() else {
            return None;
        };
        let [bound] = project.types.type_param_bounds.get(parameter)?.as_slice() else {
            return None;
        };
        if !bound.args.is_empty()
            || project.hir.canonical_source_symbol(bound.spec_symbol)? != region.symbol
        {
            return None;
        }
        let etas_hir::HirTypeDeclBody::Representation(representation) = declaration.body else {
            return None;
        };
        let etas_hir::HirType::Record { fields, .. } = project.hir.types.get(representation)?
        else {
            return None;
        };
        let [field] = fields.as_slice() else {
            return None;
        };
        let field_symbol = project.symbols.get(field.symbol)?;
        if field_symbol.visibility != etas_hir::Visibility::Private
            || field_symbol.name != "relative"
        {
            return None;
        }
        let etas_types::SymbolTypeFact::NominalType {
            constructor,
            representation: Some(representation),
            ..
        } = project.types.symbol_types.get(&declaration.symbol)?
        else {
            return None;
        };
        let Some(etas_types::Type::Record(record)) = project.type_store.get(*representation) else {
            return None;
        };
        let [field] = record.fields.as_slice() else {
            return None;
        };
        (field.name == "relative"
            && matches!(
                project.type_store.get(field.ty),
                Some(etas_types::Type::Primitive(
                    etas_types::PrimitiveType::String
                ))
            ))
        .then_some(etas_types::TypeId(constructor.0))
    })
}
