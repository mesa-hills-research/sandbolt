use super::*;
use sandbolt_bytecode::decoration::{self, Kind};

pub(super) struct ClassDefinition {
    pub(super) identity: Option<UnitAtom>,
    pub(super) name: FieldKey,
    pub(super) superclass: u16,
    pub(super) constructor: u16,
    pub(super) prototype: u16,
    pub(super) decorators: Vec<(u16, u16)>,
}

struct Element {
    index: usize,
    key: FieldKey,
    kind: Kind,
    value: ElementValue,
    is_static: bool,
    decorators: Vec<(u16, u16)>,
    initializers: Option<UnitAtom>,
    extra: Option<UnitAtom>,
}

#[derive(Clone, Copy)]
enum ElementValue {
    Field,
    Method(MethodKind, u16),
    Accessor(u16, u16),
}

impl Emitter<'_> {
    pub(super) fn evaluate_decorators(
        &mut self,
        expressions: &[ExprId],
    ) -> Result<Vec<(u16, u16)>> {
        self.charge(std::mem::size_of_val(expressions))?;
        let mut decorators = Vec::with_capacity(expressions.len());
        for &expression in expressions {
            if !self.callee(expression, None)? {
                self.plain(Opcode::Undefined);
                self.plain(Opcode::Swap);
            }
            let function = self.stash()?;
            let receiver = self.stash()?;
            decorators.push((receiver, function));
        }
        Ok(decorators)
    }

    pub(super) fn decorated_class(
        &mut self,
        class: &Class,
        span: Span,
        definition: ClassDefinition,
    ) -> Result {
        use Opcode::*;
        let scope = self.f().scope;
        let mut static_fields = Vec::new();
        let mut instance_fields = Vec::new();
        let mut elements = Vec::new();
        for (index, element) in class.elements.iter().enumerate() {
            let record = match element {
                ClassElement::Method {
                    kind: MethodKind::Constructor,
                    ..
                } => continue,
                ClassElement::StaticBlock(body) => {
                    static_fields.push(Init::StaticBlock(body));
                    continue;
                }
                ClassElement::Method {
                    key,
                    kind,
                    function,
                    is_static,
                    decorators,
                } => {
                    let decorators = self.evaluate_decorators(decorators)?;
                    let field_key = self.field_key(key, span, index, scope)?;
                    let home = if *is_static {
                        definition.constructor
                    } else {
                        definition.prototype
                    };
                    let name = self.prepare_element_method(key, field_key, *kind, home)?;
                    self.function(function, name, false, true, None)?;
                    self.finish_element_method(field_key, *kind);
                    Element {
                        index,
                        key: field_key,
                        kind: match kind {
                            MethodKind::Getter => Kind::Getter,
                            MethodKind::Setter => Kind::Setter,
                            _ => Kind::Method,
                        },
                        value: ElementValue::Method(*kind, self.stash()?),
                        is_static: *is_static,
                        decorators,
                        initializers: None,
                        extra: None,
                    }
                }
                ClassElement::Field {
                    key,
                    initializer,
                    is_static,
                    is_accessor,
                    decorators,
                } => {
                    let decorators = self.evaluate_decorators(decorators)?;
                    let field_key = self.field_key(key, span, index, scope)?;
                    let (initializers, extra) = if decorators.is_empty() {
                        (None, None)
                    } else {
                        let list = self.initializer_list("field-values", index)?;
                        let extra = self.initializer_list("field-extras", index)?;
                        (Some(list), Some(extra))
                    };
                    let fields = if *is_static {
                        &mut static_fields
                    } else {
                        &mut instance_fields
                    };
                    let (kind, value) = if *is_accessor {
                        let home = if *is_static {
                            definition.constructor
                        } else {
                            definition.prototype
                        };
                        let storage =
                            self.atom(&format!("<accessor-storage:{}:{index}>", span.start))?;
                        self.private_symbol(storage, scope, VarKind::Const)?;
                        fields.push(Init::AutoAccessor(
                            field_key,
                            storage,
                            *initializer,
                            initializers,
                        ));
                        let mut methods = [0; 2];
                        for (slot, kind) in methods
                            .iter_mut()
                            .zip([MethodKind::Getter, MethodKind::Setter])
                        {
                            let name = self.prepare_element_method(key, field_key, kind, home)?;
                            self.auto_accessor(span, storage, name, kind)?;
                            self.finish_element_method(field_key, kind);
                            *slot = self.stash()?;
                        }
                        let [get, set] = methods;
                        (Kind::Accessor, ElementValue::Accessor(get, set))
                    } else {
                        fields.push(Init::Field(field_key, *initializer, initializers));
                        (Kind::Field, ElementValue::Field)
                    };
                    if let Some(extra) = extra {
                        fields.push(Init::Extra(extra));
                    }
                    Element {
                        index,
                        key: field_key,
                        kind,
                        value,
                        is_static: *is_static,
                        decorators,
                        initializers,
                        extra,
                    }
                }
            };
            self.charge(size_of::<Element>())?;
            elements.push(record);
        }

        self.get(definition.superclass);
        self.plain(Undefined);
        self.plain(Undefined);
        self.unsigned(DecoratorOperation, u32::from(decoration::MAKE_METADATA));
        let metadata = self.stash()?;
        let mut instance_private = Vec::new();
        let mut static_private = Vec::new();
        let mut method_extras = [None, None];
        // Evaluate expressions in source order, then decorate methods before fields.
        for (is_static, field) in [(true, false), (false, false), (true, true), (false, true)] {
            let (private, home) = if is_static {
                (&mut static_private, definition.constructor)
            } else {
                (&mut instance_private, definition.prototype)
            };
            for element in elements
                .iter()
                .filter(|el| el.is_static == is_static && (el.kind == Kind::Field) == field)
            {
                let extra = if let Some(extra) = element.extra {
                    Some(extra)
                } else if !element.decorators.is_empty() {
                    let extra = &mut method_extras[usize::from(is_static)];
                    if extra.is_none() {
                        *extra =
                            Some(self.initializer_list("method-extras", usize::from(is_static))?);
                    }
                    *extra
                } else {
                    None
                };
                self.decorate_element(element, home, metadata, extra, private)?;
            }
        }
        self.complete_private_accessors(&mut instance_private, &mut static_private);
        if let Some(extra) = method_extras[0] {
            instance_private.push(Init::Extra(extra));
        }
        instance_private.append(&mut instance_fields);
        self.set_instance_initializer(span, definition.prototype, &instance_private)?;
        self.run_static_initializer(
            span,
            definition.constructor,
            definition.constructor,
            &static_private,
            false,
        )?;

        let (constructor, class_extra) = if definition.decorators.is_empty() {
            (definition.constructor, None)
        } else {
            let extra = self.initializer_list("class-extras", 0)?;
            self.get(definition.constructor);
            for &(receiver, function) in definition.decorators.iter().rev() {
                self.get(receiver);
                self.get(function);
                self.decoration_key(definition.name);
                self.plain(Undefined);
                self.get(metadata);
                self.plain(Undefined);
                self.read(extra);
                self.unsigned(DecoratorStep, Kind::Class as u32);
            }
            (self.stash()?, Some(extra))
        };
        self.get(constructor);
        self.plain(Undefined);
        self.get(metadata);
        self.unsigned(DecoratorOperation, u32::from(decoration::PUBLISH_METADATA));
        if let Some(identity) = definition.identity {
            self.ir(IrOp::ScopePutVarInit(self.scoped(identity)));
        } else {
            self.plain(Drop);
        }
        let mut static_init = Vec::new();
        if let Some(extra) = method_extras[1] {
            static_init.push(Init::Extra(extra));
        }
        static_init.append(&mut static_fields);
        if let Some(extra) = class_extra {
            static_init.push(Init::Extra(extra));
        }
        self.run_static_initializer(
            span,
            constructor,
            definition.constructor,
            &static_init,
            true,
        )?;
        self.get(constructor);
        Ok(())
    }

    fn initializer_list(&mut self, purpose: &str, index: usize) -> Result<UnitAtom> {
        let name = self.atom(&format!("<decorator-{purpose}:{index}>"))?;
        self.bind(name, VarKind::Const, self.f().scope)?;
        self.op(Opcode::ArrayFrom, Operands::Call(0));
        self.ir(IrOp::ScopePutVarInit(self.scoped(name)));
        Ok(name)
    }

    fn decoration_key(&mut self, key: FieldKey) {
        match key {
            FieldKey::Atom(key) => self.named(Opcode::PushAtomValue, key),
            FieldKey::Computed(key) | FieldKey::Private(key) => self.read(key),
        }
    }

    fn prepare_element_method(
        &mut self,
        source_key: &Name,
        key: FieldKey,
        kind: MethodKind,
        home: u16,
    ) -> Result<UnitAtom> {
        self.get(home);
        if let (FieldKey::Private(name), Name::Private(id)) = (key, source_key) {
            self.private_method_name(name, kind, id)
        } else {
            self.decoration_key(key);
            Ok(BuiltinAtom::EmptyString.id())
        }
    }

    fn finish_element_method(&mut self, key: FieldKey, kind: MethodKind) {
        if matches!(key, FieldKey::Private(_)) {
            self.plain(Opcode::SetHomeObject);
            self.plain(Opcode::Nip);
        } else {
            self.unsigned(Opcode::DecoratorOperation, u32::from(method_flags(kind)));
        }
    }

    fn install_decorated_method(
        &mut self,
        element: &Element,
        kind: MethodKind,
        home: u16,
        method: u16,
        private: &mut Vec<Init<'_>>,
    ) -> Result {
        if let FieldKey::Private(name) = element.key {
            let symbol = match self.private_member(name) {
                PrivateMember::Accessor { setter } if kind == MethodKind::Setter => setter,
                _ => name,
            };
            let local = self.atom(&format!(
                "<decorated-private:{}:{}>",
                element.index,
                method_flags(kind)
            ))?;
            self.bind(local, VarKind::Const, self.f().scope)?;
            self.get(method);
            self.ir(IrOp::ScopePutVarInit(self.scoped(local)));
            private.push(Init::PrivateMethod(symbol, local));
        } else {
            self.get(home);
            self.decoration_key(element.key);
            self.get(method);
            self.unsigned(
                Opcode::DecoratorOperation,
                u32::from(method_flags(kind) | decoration::METHOD_PREPARED),
            );
            self.plain(Opcode::Drop);
        }
        Ok(())
    }

    fn decorate_element(
        &mut self,
        element: &Element,
        home: u16,
        metadata: u16,
        extra: Option<UnitAtom>,
        private: &mut Vec<Init<'_>>,
    ) -> Result {
        use Opcode::*;
        let value = if let Some(extra) = extra {
            match element.value {
                ElementValue::Field => self.plain(Undefined),
                ElementValue::Method(_, method) => self.get(method),
                ElementValue::Accessor(get, set) => {
                    self.plain(Object);
                    for (name, method) in [(BuiltinAtom::Get, get), (BuiltinAtom::SetName, set)] {
                        self.get(method);
                        self.named(DefineField, name.id());
                    }
                }
            }
            let is_private = matches!(element.key, FieldKey::Private(_));
            let mut flags = element.kind as u8;
            if is_private {
                flags |= decoration::PRIVATE;
            }
            if element.is_static {
                flags |= decoration::STATIC;
            }
            for &(receiver, function) in element.decorators.iter().rev() {
                self.get(receiver);
                self.get(function);
                self.decoration_key(element.key);
                if let FieldKey::Private(name) = element.key
                    && let PrivateMember::Accessor { setter } = self.private_member(name)
                {
                    self.read(setter);
                } else {
                    self.plain(Undefined);
                }
                self.get(metadata);
                if let Some(initializers) = element.initializers {
                    self.read(initializers);
                } else {
                    self.plain(Undefined);
                }
                self.read(extra);
                self.unsigned(DecoratorStep, u32::from(flags));
            }
            match element.value {
                ElementValue::Field => {
                    self.plain(Drop);
                    ElementValue::Field
                }
                ElementValue::Method(kind, _) => ElementValue::Method(kind, self.stash()?),
                ElementValue::Accessor(_, _) => {
                    self.named(GetField2, BuiltinAtom::Get.id());
                    let get = self.stash()?;
                    self.named(GetField, BuiltinAtom::SetName.id());
                    ElementValue::Accessor(get, self.stash()?)
                }
            }
        } else {
            element.value
        };
        match value {
            ElementValue::Field => (),
            ElementValue::Method(kind, method) => {
                self.install_decorated_method(element, kind, home, method, private)?
            }
            ElementValue::Accessor(get, set) => {
                self.install_decorated_method(element, MethodKind::Getter, home, get, private)?;
                self.install_decorated_method(element, MethodKind::Setter, home, set, private)?;
            }
        }
        Ok(())
    }
}
