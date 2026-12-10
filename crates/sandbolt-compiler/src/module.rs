use crate::{
    CompileError,
    emit::{Emitter, Result, Slot, string},
};
use sandbolt_bytecode::{
    BuiltinAtom, ClosureKind, ExportEntry, ImportAttribute, ImportEntry, RequestedModule, UnitAtom,
    VarKind,
};
use sandbolt_syntax::{ExportDeclaration, ImportBinding, ModuleName, ModuleRequest, Stmt, StmtId};
use std::collections::HashMap;
use std::hash::{BuildHasher, Hash};

/// Makes room for one more entry in `map`, and gives the bytes its table grew
/// by. A table has up to 8/7 as many buckets as it holds entries, and a
/// control byte for each, so twice the entries' size covers it.
fn grow<K: Eq + Hash, V, S: BuildHasher>(map: &mut HashMap<K, V, S>) -> Result<usize> {
    let before = map.capacity();
    map.try_reserve(1).map_err(|_| CompileError::OutOfMemory)?;
    Ok((map.capacity() - before) * 2 * (size_of::<(K, V)>() + 1))
}

impl Emitter<'_> {
    fn module_name(&mut self, name: &ModuleName) -> Result<UnitAtom> {
        match name {
            ModuleName::Identifier(name) => self.atom(name),
            ModuleName::String(value) => self.atom_string(string(value)),
        }
    }

    fn request(&mut self, request: &ModuleRequest) -> Result<u32> {
        let name = self.atom_string(string(&request.specifier))?;
        let mut attributes = Vec::new();
        for attribute in &request.attributes {
            let key = self.module_name(&attribute.key)?;
            let value = self.atom_string(string(&attribute.value))?;
            attributes.push(ImportAttribute { key, value });
        }
        attributes.sort_unstable_by_key(|a| a.key.raw());
        let phase = match request.phase {
            sandbolt_syntax::ImportPhase::Evaluation => sandbolt_bytecode::ImportPhase::Evaluation,
            sandbolt_syntax::ImportPhase::Source => sandbolt_bytecode::ImportPhase::Source,
            sandbolt_syntax::ImportPhase::Defer => sandbolt_bytecode::ImportPhase::Defer,
        };
        let request = RequestedModule {
            name,
            attributes,
            phase,
        };
        if let Some(&i) = self.requests.get(&request) {
            return Ok(i);
        }
        // The map keeps a copy of each request beside the module's list.
        let growth = grow(&mut self.requests)?;
        self.charge(growth + size_of_val(request.attributes.as_slice()))?;
        let oom = |_| CompileError::OutOfMemory;
        let mut attributes = Vec::new();
        attributes
            .try_reserve_exact(request.attributes.len())
            .map_err(oom)?;
        attributes.extend_from_slice(&request.attributes);
        let module = self.fm().module.as_mut().expect("module entry function");
        let i =
            u32::try_from(module.requested_modules.len()).map_err(|_| CompileError::OutOfMemory)?;
        module.requested_modules.try_reserve(1).map_err(oom)?;
        module.requested_modules.push(RequestedModule {
            attributes,
            ..request
        });
        self.requests.insert(request, i);
        Ok(i)
    }

    pub(crate) fn module_entries(&mut self, body: &[StmtId]) -> Result {
        if self.f().module.is_none() {
            return Ok(());
        }
        for &id in body {
            match &self.ast().stmt(id).kind {
                Stmt::Import(import) => {
                    let requested_module = self.request(&import.request)?;
                    for binding in &import.bindings {
                        let (name, import_name) = match binding {
                            ImportBinding::Default(local) => {
                                (local, Some(BuiltinAtom::Default.id()))
                            }
                            ImportBinding::Namespace(local) => (local, None),
                            ImportBinding::Named { imported, local } => {
                                (local, Some(self.module_name(imported)?))
                            }
                        };
                        let name = self.atom(&name.name)?;
                        let Slot::Capture(closure_var) = self.bind(name, VarKind::Const, 0)? else {
                            unreachable!()
                        };
                        self.fm().bytecode.closure_vars[usize::from(closure_var)].kind =
                            ClosureKind::ModuleImport;
                        if let Some(import_name) = import_name {
                            let growth = grow(&mut self.named_imports)?;
                            self.charge(growth)?;
                            self.named_imports
                                .entry(closure_var)
                                .or_insert((requested_module, import_name));
                        }
                        self.fm()
                            .module
                            .as_mut()
                            .expect("module entry function")
                            .imports
                            .push(ImportEntry {
                                requested_module,
                                import_name,
                                closure_var,
                            });
                    }
                }
                Stmt::Export(
                    ExportDeclaration::Named {
                        request: Some(request),
                        ..
                    }
                    | ExportDeclaration::All { request, .. },
                ) => {
                    self.request(request)?;
                }
                _ => (),
            }
        }
        for &id in body {
            let Stmt::Export(export) = &self.ast().stmt(id).kind else {
                continue;
            };
            match export {
                ExportDeclaration::Named {
                    specifiers,
                    request,
                } => {
                    let requested_module = request.as_ref().map(|m| self.request(m)).transpose()?;
                    for s in specifiers {
                        let local = self.module_name(&s.local)?;
                        let exported = self.module_name(&s.exported)?;
                        if let Some(requested_module) = requested_module {
                            self.add_export(ExportEntry::Indirect {
                                export_name: exported,
                                requested_module,
                                import_name: Some(local),
                            });
                        } else {
                            self.local_export(local, exported, id)?;
                        }
                    }
                }
                ExportDeclaration::Declaration(decl) => {
                    let mut names = Vec::new();
                    match &self.ast().stmt(*decl).kind {
                        Stmt::Declaration(d) => {
                            for entry in &d.entries {
                                self.pattern_atoms(entry.binding, &mut names)?;
                            }
                        }
                        Stmt::Function(function) => {
                            if let Some(name) = &function.name {
                                names.push(self.atom(&name.name)?);
                            }
                        }
                        Stmt::Class(class) => {
                            if let Some(name) = &class.name {
                                names.push(self.atom(&name.name)?);
                            }
                        }
                        _ => (),
                    }
                    for name in names {
                        self.local_export(name, name, id)?;
                    }
                }
                ExportDeclaration::DefaultDeclaration(decl) => {
                    let name = match &self.ast().stmt(*decl).kind {
                        Stmt::Function(f) => f.name.as_ref(),
                        Stmt::Class(c) => c.name.as_ref(),
                        _ => None,
                    };
                    let local = name
                        .map(|name| self.atom(&name.name))
                        .transpose()?
                        .unwrap_or(BuiltinAtom::DefaultExport.id());
                    self.local_export(local, BuiltinAtom::Default.id(), id)?;
                }
                ExportDeclaration::DefaultExpression(_) => self.local_export(
                    BuiltinAtom::DefaultExport.id(),
                    BuiltinAtom::Default.id(),
                    id,
                )?,
                ExportDeclaration::All { alias, request } => {
                    let requested_module = self.request(request)?;
                    if let Some(alias) = alias {
                        let export_name = self.module_name(alias)?;
                        self.add_export(ExportEntry::Indirect {
                            export_name,
                            requested_module,
                            import_name: None,
                        });
                    } else {
                        self.add_export(ExportEntry::Star { requested_module });
                    }
                }
            }
        }
        Ok(())
    }

    fn local_export(&mut self, name: UnitAtom, export_name: UnitAtom, at: StmtId) -> Result {
        let Some(Slot::Capture(closure_var)) = self.declaration_slot(0, name) else {
            return Err(self.error(self.ast().stmt(at).span, "Export has no local binding"));
        };
        if let Some(&(requested_module, import_name)) = self.named_imports.get(&closure_var) {
            self.add_export(ExportEntry::Indirect {
                export_name,
                requested_module,
                import_name: Some(import_name),
            });
        } else {
            self.add_export(ExportEntry::Local {
                export_name,
                closure_var,
            });
        }
        Ok(())
    }

    fn add_export(&mut self, export: ExportEntry) {
        self.fm()
            .module
            .as_mut()
            .expect("module entry function")
            .exports
            .push(export);
    }
}
