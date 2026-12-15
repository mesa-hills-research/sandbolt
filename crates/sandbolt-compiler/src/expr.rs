use crate::{
    CompileError,
    class::PrivateMember,
    emit::{Emitter, Result, string},
};
use sandbolt_bytecode::*;
use sandbolt_syntax::*;

#[derive(Clone, Copy)]
pub(crate) enum Reference {
    Binding(ScopedName),
    Dynamic(ScopedName, u16),
    Field(UnitAtom),
    Element,
    Super,
    Private(UnitAtom, PrivateMember),
    Invalid,
}

impl Reference {
    pub(crate) fn width(self) -> u8 {
        match self {
            Self::Binding(_) | Self::Invalid => 0,
            Self::Field(_) => 1,
            Self::Super => 3,
            _ => 2,
        }
    }
}

fn binary(op: BinaryOp) -> Opcode {
    use BinaryOp::*;
    match op {
        Add => Opcode::Add,
        Sub => Opcode::Sub,
        Mul => Opcode::Mul,
        Div => Opcode::Div,
        Rem => Opcode::Mod,
        Pow => Opcode::Pow,
        Shl => Opcode::Shl,
        Shr => Opcode::Sar,
        UShr => Opcode::Shr,
        BitAnd => Opcode::And,
        BitXor => Opcode::Xor,
        BitOr => Opcode::Or,
        Lt => Opcode::Lt,
        Le => Opcode::Lte,
        Gt => Opcode::Gt,
        Ge => Opcode::Gte,
        Eq => Opcode::Eq,
        Ne => Opcode::Neq,
        StrictEq => Opcode::StrictEq,
        StrictNe => Opcode::StrictNeq,
        In => Opcode::In,
        Instanceof => Opcode::Instanceof,
        And | Or | Nullish => unreachable!(),
    }
}

impl Emitter<'_> {
    pub(crate) fn expression(&mut self, id: ExprId) -> Result {
        self.descent(|e| e.expr(id, None))
    }

    /// Compiles an expression whose value the function returns at once, so
    /// that a call in its tail position (ECMA-262 15.10.2) replaces the
    /// caller's frame. The caller has checked that the function's calls can
    /// be in tail position at all ([`Emitter::in_tail_position`]).
    pub(crate) fn tail_expression(&mut self, id: ExprId) -> Result {
        self.descent(|e| e.expr_at(id, None, true))
    }

    fn operand(&mut self, id: ExprId, tail: bool) -> Result {
        if tail {
            self.tail_expression(id)
        } else {
            self.expression(id)
        }
    }

    pub(crate) fn unparen(&self, mut id: ExprId) -> ExprId {
        while let Expr::Parenthesized(inner) = self.ast().expr(id).kind {
            id = inner;
        }
        id
    }

    fn is_eval(&self, callee: ExprId) -> bool {
        matches!(&self.ast().expr(self.unparen(callee)).kind, Expr::Identifier(i) if i.name == "eval")
    }

    /// Lists where the direct calls of `eval` start.
    pub(crate) fn find_eval_calls(&mut self) -> Result {
        let mut calls: Vec<u32> = (self.ast().expressions().iter())
            .filter_map(|node| match &node.kind {
                Expr::Call {
                    callee,
                    optional: false,
                    ..
                } if self.is_eval(*callee) => Some(node.span.start),
                _ => None,
            })
            .collect();
        self.charge(calls.len().saturating_mul(size_of::<u32>()))?;
        calls.sort_unstable();
        self.eval_calls = calls;
        Ok(())
    }

    /// Whether `id` holds a direct call of `eval`, here or in a function
    /// inside it.
    fn calls_eval(&self, id: ExprId) -> bool {
        let span = self.ast().expr(id).span;
        let first = self.eval_calls.partition_point(|&start| start < span.start);
        self.eval_calls
            .get(first)
            .is_some_and(|&start| start < span.end)
    }

    pub(crate) fn expression_named(&mut self, id: ExprId, name: Option<UnitAtom>) -> Result {
        let id = self.unparen(id);
        let node = self.ast().expr(id);
        self.source_loc(node.span);
        match &node.kind {
            Expr::Function(function) if function.name.is_none() && name.is_some() => {
                self.function(function, name.unwrap_or_default(), true, false, None)
            }
            Expr::Class(class) if class.name.is_none() && name.is_some() => {
                self.class(class, node.span, name)
            }
            _ => self.expression(id),
        }
    }

    pub(crate) fn anonymous_definition(&self, id: ExprId) -> bool {
        match &self.ast().expr(self.unparen(id)).kind {
            Expr::Function(f) => f.name.is_none(),
            Expr::Class(c) => c.name.is_none(),
            _ => false,
        }
    }

    fn expr(&mut self, id: ExprId, chain: Option<u32>) -> Result {
        self.expr_at(id, chain, false)
    }

    fn expr_at(&mut self, id: ExprId, chain: Option<u32>, tail: bool) -> Result {
        use Opcode::*;
        let node = self.ast().expr(id);
        self.source_loc(node.span);
        match &node.kind {
            Expr::Identifier(id) => {
                let atom = self.atom(&id.name)?;
                self.read(atom);
            }
            Expr::PrivateIdentifier(id) => {
                let atom = self.private_atom(id)?;
                self.read(atom);
            }
            Expr::This => self.read_internal("<this>")?,
            Expr::NewTarget => self.read_internal("<new.target>")?,
            Expr::Super => {
                return Err(self.error(
                    node.span,
                    "Expected a reference to a superclass member or constructor",
                ));
            }
            Expr::Null => self.plain(Null),
            Expr::Boolean(value) => self.plain(if *value { PushTrue } else { PushFalse }),
            Expr::Number(literal) => self.number(literal)?,
            Expr::String(literal) => self.push_string(&literal.value)?,
            Expr::RegExp(regex) => {
                let flags = regex.flags.bytes().fold(0, |bits, flag| {
                    bits | match flag {
                        b'g' => 1,
                        b'i' => 2,
                        b'm' => 4,
                        b's' => 8,
                        b'u' => 16,
                        b'y' => 32,
                        b'd' => 64,
                        b'v' => 256,
                        _ => 0,
                    }
                });
                let constant = self.constant(ConstEntry::RegExp {
                    pattern: string(&regex.pattern),
                    flags,
                })?;
                self.op(PushConst, Operands::Constant(constant));
            }
            Expr::Array { items, .. } => self.array_literal(items)?,
            Expr::Object { properties, .. } => self.object(properties)?,
            Expr::Function(f) => {
                let name = f
                    .name
                    .as_ref()
                    .map(|i| self.atom(&i.name))
                    .transpose()?
                    .unwrap_or(BuiltinAtom::EmptyString.id());
                self.function(f, name, true, false, None)?;
            }
            Expr::Class(c) => self.class(c, node.span, None)?,
            Expr::Template(t) => self.template(t)?,
            Expr::TaggedTemplate { tag, template } => self.tagged_template(*tag, template, tail)?,
            Expr::Parenthesized(id) => self.operand(*id, tail)?,
            Expr::Sequence(items) => {
                for (i, expr) in items.iter().enumerate() {
                    let last = i + 1 == items.len();
                    self.operand(*expr, tail && last)?;
                    if !last {
                        self.plain(Drop);
                    }
                }
            }
            Expr::Unary { op, argument } => self.unary(*op, *argument)?,
            Expr::Update {
                op,
                argument,
                prefix,
            } => self.update(*op, *argument, *prefix)?,
            Expr::Binary { op, left, right } => self.binary(*op, *left, *right, tail)?,
            Expr::Conditional {
                test,
                consequent,
                alternate,
            } => {
                let no = self.label();
                let done = self.label();
                self.expression(*test)?;
                self.if_false(no);
                self.operand(*consequent, tail)?;
                self.jump(done);
                self.mark(no);
                self.operand(*alternate, tail)?;
                self.mark(done);
            }
            Expr::Assignment { op, target, value } => self.assignment(*op, *target, *value)?,
            Expr::Member {
                object,
                key,
                optional,
            } => self.member(*object, key, *optional, chain, false)?,
            Expr::Call {
                callee,
                arguments,
                optional,
            } => self.call(*callee, arguments, *optional, chain, false, tail)?,
            Expr::Chain(inner) => self.chain(*inner, false, tail)?,
            Expr::New { callee, arguments } => {
                self.call(*callee, arguments, false, None, true, false)?
            }
            Expr::ImportMeta => self.unsigned(SpecialObject, 6),
            Expr::ImportCall {
                phase,
                specifier,
                options,
            } => {
                self.expression(*specifier)?;
                if let Some(options) = options {
                    self.expression(*options)?;
                } else {
                    self.plain(Undefined);
                }
                match phase {
                    sandbolt_syntax::ImportPhase::Evaluation => self.plain(Import),
                    sandbolt_syntax::ImportPhase::Source => self.unsigned(PhasedImport, 1),
                    sandbolt_syntax::ImportPhase::Defer => self.unsigned(PhasedImport, 2),
                }
            }
            Expr::Yield { argument, delegate } => self.yield_expression(*argument, *delegate)?,
        }
        Ok(())
    }

    pub(crate) fn read_internal(&mut self, key: &str) -> Result {
        let name = self.atom(key)?;
        if self.current == 0
            && !self.f().scope().names.contains_key(&name)
            && !self.local_binding(self.scoped(name))
        {
            match key {
                "<this>" => {
                    if matches!(
                        self.options.goal,
                        ParseGoal::DirectEval {
                            allow_super_call: true,
                            ..
                        }
                    ) {
                        self.read(name);
                    } else if self.f().module.is_some() {
                        self.plain(Opcode::Undefined);
                    } else {
                        self.plain(Opcode::PushThis);
                    }
                }
                "<new.target>" => self.unsigned(Opcode::SpecialObject, 3),
                "<home_object>" => self.unsigned(Opcode::SpecialObject, 4),
                "<active_function>" => self.unsigned(Opcode::SpecialObject, 2),
                _ => unreachable!(),
            }
        } else {
            self.read(name);
        }
        Ok(())
    }

    pub(crate) fn push_string(&mut self, literal: &JsStrLit) -> Result {
        if literal.units().next().is_none() {
            self.plain(Opcode::PushEmptyString);
        } else {
            let index = self.constant(ConstEntry::String(string(literal)))?;
            self.op(Opcode::PushConst, Operands::Constant(index));
        }
        Ok(())
    }

    fn number(&mut self, number: &NumericLiteral) -> Result {
        if let NumericKind::BigInt { radix } = number.kind {
            let raw = number.raw.strip_suffix('n').unwrap_or(&number.raw);
            let digits = if radix == 10 { raw } else { &raw[2..] };
            let value = bigint_constant(digits, radix);
            let small = match radix {
                10 => value.parse::<i32>().ok(),
                _ => u64::from_str_radix(&value[2..], u32::from(radix))
                    .ok()
                    .and_then(|n| i32::try_from(n).ok()),
            };
            if let Some(small) = small {
                self.op(Opcode::PushBigintI32, Operands::Signed(small));
            } else {
                let c = self.constant(ConstEntry::BigInt(value))?;
                self.op(Opcode::PushConst, Operands::Constant(c));
            }
        } else if let Some(num) = number.parse_numeric_value() {
            if num == f64::from(num as i32) {
                self.int(num as i32);
            } else {
                let c = self.constant(ConstEntry::Float(num))?;
                self.op(Opcode::PushConst, Operands::Constant(c));
            }
        }
        Ok(())
    }

    pub(crate) fn property_key(&mut self, key: &Name) -> Result<Option<UnitAtom>> {
        let static_name = match key {
            Name::Ident(id) => self.atom(&id.name)?,
            Name::String(value) => self.atom_string(string(&value.value))?,
            Name::Private(id) => self.private_atom(id)?,
            Name::Number(literal) => {
                self.number(literal)?;
                self.plain(Opcode::ToPropkey);
                return Ok(None);
            }
            Name::Computed(expression) => {
                self.expression(*expression)?;
                self.plain(Opcode::ToPropkey);
                return Ok(None);
            }
        };
        Ok(Some(static_name))
    }

    pub(crate) fn private_atom(&mut self, ident: &Ident) -> Result<UnitAtom> {
        if ident.name.starts_with('#') {
            self.atom(&ident.name)
        } else {
            self.atom(&format!("#{}", ident.name))
        }
    }

    pub(crate) fn computed_value(&mut self, value: ExprId) -> Result {
        let node = self.ast().expr(self.unparen(value));
        if let Expr::Class(class) = &node.kind
            && class.name.is_none()
        {
            return self.computed_class(class, node.span);
        }
        self.expression(value)?;
        if self.anonymous_definition(value) {
            self.plain(Opcode::SetNameComputed);
        }
        Ok(())
    }

    fn object(&mut self, props: &[Property]) -> Result {
        use Opcode::*;
        self.plain(Object);
        for prop in props {
            match prop {
                Property::Value { key, value } => {
                    let key = self.property_key(key)?;
                    if self.options.annex_b && key == Some(BuiltinAtom::Proto.id()) {
                        self.expression(*value)?;
                        self.plain(SetProto);
                    } else if let Some(key) = key {
                        self.expression_named(*value, Some(key))?;
                        self.named(DefineField, key);
                    } else {
                        self.computed_value(*value)?;
                        self.plain(DefineArrayEl);
                        self.plain(Drop);
                    }
                }
                Property::Shorthand(name) | Property::CoverInitialized { key: name, .. } => {
                    let name = self.atom(&name.name)?;
                    self.read(name);
                    self.named(DefineField, name);
                }
                Property::Method {
                    key,
                    kind,
                    function,
                } => {
                    let key = self.property_key(key)?;
                    self.function(
                        function,
                        key.unwrap_or(BuiltinAtom::EmptyString.id()),
                        false,
                        true,
                        None,
                    )?;
                    let flags = method_flags(*kind) | 4;
                    if let Some(key) = key {
                        self.flag(DefineMethod, key, flags);
                    } else {
                        self.unsigned(DefineMethodComputed, u32::from(flags));
                    }
                }
                Property::Spread(expr) => {
                    self.expression(*expr)?;
                    self.plain(Null);
                    self.unsigned(CopyDataProperties, 6);
                    self.plain(Drop);
                    self.plain(Drop);
                }
            }
        }
        Ok(())
    }

    fn array_literal(&mut self, items: &[Option<Item>]) -> Result {
        // Keep the additional live operands bounded.
        const MAX_PACKED_ELEMENTS: usize = 16;
        if (1..=MAX_PACKED_ELEMENTS).contains(&items.len())
            && items.iter().all(|item| match *item {
                Some(Item::Value(value)) => matches!(
                    self.ast().expr(self.unparen(value)).kind,
                    Expr::Null | Expr::Boolean(_) | Expr::Number(_) | Expr::String(_)
                ),
                _ => false,
            })
        {
            for item in items {
                let Some(Item::Value(value)) = *item else {
                    unreachable!()
                };
                self.expression(value)?;
            }
            self.op(Opcode::ArrayFrom, Operands::Call(items.len() as u16));
            return Ok(());
        }
        self.array(items.iter().copied(), true)
    }

    pub(crate) fn array(
        &mut self,
        items: impl IntoIterator<Item = Option<Item>>,
        holes: bool,
    ) -> Result {
        use Opcode::*;
        self.op(ArrayFrom, Operands::Call(0));
        self.int(0);
        let mut trailing_hole = false;
        for item in items {
            trailing_hole = item.is_none();
            match item {
                Some(Item::Value(value)) => {
                    self.expression(value)?;
                    self.plain(DefineArrayEl);
                    self.plain(Inc);
                }
                Some(Item::Spread(value)) => {
                    self.expression(value)?;
                    self.plain(Append);
                }
                None => self.plain(Inc),
            }
        }
        if holes && trailing_hole {
            self.plain(Dup1);
            self.named(PutField, BuiltinAtom::Length.id());
        } else {
            self.plain(Drop);
        }
        Ok(())
    }

    fn template(&mut self, t: &Template) -> Result {
        if let Some(head) = t.elements.first().and_then(|e| e.cooked.as_ref()) {
            self.push_string(head)?;
        } else {
            self.plain(Opcode::PushEmptyString);
        }
        for (&expr, element) in t.substitutions.iter().zip(&t.elements[1..]) {
            self.expression(expr)?;
            self.plain(Opcode::ToPropkey);
            self.plain(Opcode::Add);
            if let Some(s) = element
                .cooked
                .as_ref()
                .filter(|s| s.units().next().is_some())
            {
                self.push_string(s)?;
                self.plain(Opcode::Add);
            }
        }
        Ok(())
    }

    fn tagged_template(&mut self, tag: ExprId, t: &Template, tail: bool) -> Result {
        let this = self.callee(tag, None)?;
        let c = self.constant(ConstEntry::TemplateObject(TemplateObject {
            cooked: t
                .elements
                .iter()
                .map(|e| e.cooked.as_ref().map(string))
                .collect(),
            raw: t.elements.iter().map(|e| string(&e.raw)).collect(),
        }))?;
        self.op(Opcode::PushConst, Operands::Constant(c));
        for &arg in &t.substitutions {
            self.expression(arg)?;
        }
        let argc =
            u16::try_from(t.substitutions.len() + 1).map_err(|_| CompileError::StackOverflow)?;
        let opcode = match (this, tail) {
            (true, true) => Opcode::TailCallMethod,
            (true, false) => Opcode::CallMethod,
            (false, true) => Opcode::TailCall,
            (false, false) => Opcode::Call,
        };
        self.op(opcode, Operands::Call(argc));
        Ok(())
    }

    fn binary(&mut self, op: BinaryOp, left: ExprId, right: ExprId, tail: bool) -> Result {
        use Opcode::*;
        if op == BinaryOp::In
            && let Expr::PrivateIdentifier(id) = &self.ast().expr(left).kind
        {
            self.expression(right)?;
            let atom = self.private_atom(id)?;
            self.read(atom);
            self.plain(PrivateIn);
            return Ok(());
        }
        if !self.chains_left(left) {
            self.expression(left)?;
            return self.binary_rest(op, right, tail);
        }
        // Operators chained to the left, such as `a + b + c`, compile in a
        // loop, so that a long chain doesn't nest.
        let mut chain = Vec::new();
        chain
            .try_reserve(4)
            .map_err(|_| CompileError::OutOfMemory)?;
        chain.push((op, right, tail));
        let mut left = left;
        while self.chains_left(left) {
            let node = self.ast().expr(left);
            let Expr::Binary {
                op,
                left: inner,
                right,
            } = &node.kind
            else {
                unreachable!()
            };
            self.source_loc(node.span);
            chain
                .try_reserve(1)
                .map_err(|_| CompileError::OutOfMemory)?;
            chain.push((*op, *right, false));
            left = *inner;
        }
        self.expression(left)?;
        for (op, right, tail) in chain.into_iter().rev() {
            self.binary_rest(op, right, tail)?;
        }
        Ok(())
    }

    /// Whether `id` is an operator that compiles as a link of a chain to its
    /// right, which is any but `#x in y`.
    fn chains_left(&self, id: ExprId) -> bool {
        matches!(&self.ast().expr(id).kind, Expr::Binary { op, left, .. }
            if !(*op == BinaryOp::In
                && matches!(self.ast().expr(*left).kind, Expr::PrivateIdentifier(_))))
    }

    /// Compiles an operator and its right operand, with the left's value on
    /// the stack.
    fn binary_rest(&mut self, op: BinaryOp, right: ExprId, tail: bool) -> Result {
        use Opcode::*;
        match op {
            BinaryOp::And | BinaryOp::Or | BinaryOp::Nullish => {
                let done = self.label();
                self.plain(Dup);
                match op {
                    BinaryOp::And => self.if_false(done),
                    BinaryOp::Or => self.if_true(done),
                    _ => {
                        self.plain(IsUndefinedOrNull);
                        self.if_false(done);
                    }
                }
                self.plain(Drop);
                self.operand(right, tail)?;
                self.mark(done);
            }
            _ => {
                self.expression(right)?;
                self.plain(binary(op));
            }
        }
        Ok(())
    }

    fn unary(&mut self, op: UnaryOp, id: ExprId) -> Result {
        use Opcode::*;
        let id = self.unparen(id);
        if op == UnaryOp::Delete {
            return self.delete(id, None);
        }
        if op == UnaryOp::Typeof
            && let Expr::Identifier(i) = &self.ast().expr(id).kind
        {
            let atom = self.atom(&i.name)?;
            self.ir(IrOp::ScopeGetVarUndef(self.scoped(atom)));
        } else {
            self.expression(id)?;
        }
        match op {
            UnaryOp::Void => {
                self.plain(Drop);
                self.plain(Undefined);
            }
            UnaryOp::Plus => self.plain(Plus),
            UnaryOp::Minus => self.plain(Neg),
            UnaryOp::Not => self.plain(Lnot),
            UnaryOp::BitNot => self.plain(Not),
            UnaryOp::Typeof => self.plain(Typeof),
            UnaryOp::Await => self.await_value(),
            UnaryOp::Delete => unreachable!(),
        }
        Ok(())
    }

    pub(crate) fn await_value(&mut self) {
        if self.f().module.is_some() {
            self.fm().module_await = true;
        }
        self.plain(Opcode::Await);
    }

    fn delete(&mut self, id: ExprId, chain: Option<u32>) -> Result {
        use Opcode::*;
        let node = self.ast().expr(id);
        match &node.kind {
            Expr::Chain(inner) => self.chain(*inner, true, false)?,
            Expr::Identifier(i) => {
                let atom = self.atom(&i.name)?;
                self.ir(IrOp::ScopeDeleteVar(self.scoped(atom)));
            }
            Expr::Member {
                object,
                key,
                optional,
            } => {
                if self.is_super(*object) {
                    self.super_base(key)?;
                    self.flag(ThrowError, BuiltinAtom::Super.id(), 3);
                    return Ok(());
                }
                self.descent(|e| e.expr(*object, chain))?;
                if *optional && let Some(short) = chain {
                    self.null_guard(short, false);
                }
                if let Some(atom) = self.member_key(key)? {
                    self.named(PushAtomValue, atom);
                }
                self.plain(Delete);
            }
            _ => {
                self.descent(|e| e.expr(id, chain))?;
                self.plain(Drop);
                self.plain(PushTrue);
            }
        }
        Ok(())
    }

    fn chain(&mut self, id: ExprId, deleting: bool, tail: bool) -> Result {
        let short = self.label();
        let done = self.label();
        if deleting {
            self.delete(id, Some(short))?;
        } else {
            self.descent(|e| e.expr_at(id, Some(short), tail))?;
        }
        self.jump(done);
        self.mark(short);
        self.plain(if deleting {
            Opcode::PushTrue
        } else {
            Opcode::Undefined
        });
        self.mark(done);
        Ok(())
    }

    fn null_guard(&mut self, short: u32, receiver: bool) {
        let pass = self.label();
        self.plain(Opcode::Dup);
        self.plain(Opcode::IsUndefinedOrNull);
        self.if_false(pass);
        self.plain(Opcode::Drop);
        if receiver {
            self.plain(Opcode::Drop);
        }
        self.jump(short);
        self.mark(pass);
    }

    fn is_super(&self, expr: ExprId) -> bool {
        matches!(self.ast().expr(expr).kind, Expr::Super)
    }

    fn member(
        &mut self,
        object: ExprId,
        key: &Name,
        optional: bool,
        chain: Option<u32>,
        receiver: bool,
    ) -> Result {
        use Opcode::*;
        if self.is_super(object) {
            self.super_base(key)?;
            if receiver {
                self.plain(Dup3);
                self.plain(GetSuperValue);
                self.plain(Nip);
                self.plain(Nip);
            } else {
                self.plain(GetSuperValue);
            }
        } else {
            self.descent(|e| e.expr(object, chain))?;
            if optional && let Some(short) = chain {
                self.null_guard(short, false);
            }
            if receiver {
                self.plain(Dup);
            }
            if let Name::Private(id) = key {
                let atom = self.private_atom(id)?;
                self.read(atom);
                self.get_private(self.private_member(atom));
            } else if let Some(key) = self.member_key(key)? {
                self.named(GetField, key);
            } else {
                self.plain(GetArrayEl);
            }
        }
        Ok(())
    }

    fn member_key(&mut self, key: &Name) -> Result<Option<UnitAtom>> {
        if let Name::Computed(expression) = key {
            self.expression(*expression)?;
            Ok(None)
        } else {
            self.property_key(key)
        }
    }

    fn super_base(&mut self, key: &Name) -> Result {
        self.read_internal("<this>")?;
        if let Some(atom) = self.member_key(key)? {
            self.named(Opcode::PushAtomValue, atom);
        }
        self.read_internal("<home_object>")?;
        self.plain(Opcode::GetSuper);
        self.plain(Opcode::Swap);
        Ok(())
    }

    pub(crate) fn callee(&mut self, id: ExprId, chain: Option<u32>) -> Result<bool> {
        let id = self.unparen(id);
        match &self.ast().expr(id).kind {
            Expr::Member {
                object,
                key,
                optional,
            } => {
                self.member(*object, key, *optional, chain, true)?;
                Ok(true)
            }
            Expr::Identifier(i) => {
                self.source_loc(self.ast().expr(id).span);
                let atom = self.atom(&i.name)?;
                self.ir(IrOp::ScopeGetRef(self.scoped(atom)));
                Ok(true)
            }
            Expr::Chain(inner) if matches!(self.ast().expr(*inner).kind, Expr::Member { .. }) => {
                let short = self.label();
                let end = self.label();
                self.descent(|e| e.callee(*inner, Some(short)))?;
                self.jump(end);
                self.mark(short);
                self.plain(Opcode::Undefined);
                self.plain(Opcode::Undefined);
                self.mark(end);
                Ok(true)
            }
            _ => {
                self.descent(|e| e.expr(id, chain))?;
                Ok(false)
            }
        }
    }

    /// Compiles a call. If `constructor` is set, compiles a `new`
    /// expression instead. In tail position, `tail_call` and
    /// `tail_call_method` replace the current frame.
    ///
    /// Spread calls and direct `eval` have no tail opcodes. The compiler
    /// marks these tail calls for the VM by emitting `return` immediately
    /// after the call. It can skip closing the bindings of enclosing blocks
    /// because the frame closes them on return.
    fn call(
        &mut self,
        callee: ExprId,
        args: &[Item],
        optional: bool,
        chain: Option<u32>,
        constructor: bool,
        tail: bool,
    ) -> Result {
        use Opcode::*;
        let super_call = self.is_super(callee);
        let tail = tail && !constructor && !super_call;
        let constructor_site =
            (constructor || super_call).then(|| self.ast().expr(self.unparen(callee)).span);
        let direct = !constructor && !optional && self.is_eval(callee);
        let receiver = if super_call {
            self.read_internal("<active_function>")?;
            self.plain(GetSuper);
            self.read_internal("<new.target>")?;
            false
        } else if constructor {
            self.expression(callee)?;
            self.plain(Dup);
            false
        } else if direct {
            // A function other than %eval% runs as an ordinary call with the
            // reference's `this`, which the eval instructions read below the callee.
            self.callee(callee, chain)?
        } else {
            self.callee(callee, chain)?
        };
        if optional && let Some(short) = chain {
            self.null_guard(short, receiver);
        }
        if args.iter().any(|item| matches!(item, Item::Spread(_))) {
            if !direct && !constructor && !super_call {
                if receiver {
                    self.plain(Swap);
                } else {
                    self.plain(Undefined);
                }
            }
            self.array(args.iter().copied().map(Some), false)?;
            if let Some(site) = constructor_site {
                self.source_loc(site);
            }
            if direct {
                self.ir(IrOp::ApplyEval {
                    scope: self.f().scope,
                });
            } else {
                self.unsigned(Apply, u32::from(constructor || super_call));
            }
            if tail {
                self.plain(Return);
            } else if direct {
                self.plain(Nip);
            }
        } else {
            for &arg in args {
                if let Item::Value(expr) = arg {
                    self.expression(expr)?;
                }
            }
            let argc = u16::try_from(args.len()).map_err(|_| CompileError::StackOverflow)?;
            if let Some(site) = constructor_site {
                self.source_loc(site);
            }
            if direct {
                self.ir(IrOp::DirectEval {
                    arguments: argc,
                    scope: self.f().scope,
                });
                self.plain(if tail { Return } else { Nip });
            } else {
                self.op(
                    if constructor || super_call {
                        CallConstructor
                    } else if tail && receiver {
                        TailCallMethod
                    } else if tail {
                        TailCall
                    } else if receiver {
                        CallMethod
                    } else {
                        Call
                    },
                    Operands::Call(argc),
                );
            }
        }
        if super_call {
            self.plain(Dup);
            let name = self.atom("<this>")?;
            self.ir(IrOp::ScopePutVarInit(self.scoped(name)));
            self.initialize_instance_fields()?;
        }
        Ok(())
    }

    /// The reference `name` makes. `reads_first` says its value is read
    /// before anything is stored to it, and `between` is the expression
    /// evaluated between making the reference and storing to it.
    pub(crate) fn reference_name(
        &mut self,
        name: &Ident,
        init: bool,
        reads_first: bool,
        between: Option<ExprId>,
    ) -> Result<Reference> {
        let atom = self.atom(&name.name)?;
        let binding = self.scoped(atom);
        // A direct eval in `between` can declare a variable that comes
        // before the binding the name resolves to now. The store still goes
        // to that binding, so the reference must be made first.
        let shadowed =
            || between.is_some_and(|value| self.calls_eval(value)) && self.eval_can_shadow(binding);
        if init || (self.local_binding(binding) && !shadowed()) {
            return Ok(Reference::Binding(binding));
        }
        // A global load or store by name usually works like a reference. In
        // strict code, a store to an undeclared name that hasn't been read
        // needs a reference. The name must still exist after the value is
        // computed.
        //
        // As in QuickJS-ng and V8, a store by name looks up the name after
        // computing the value rather than before. Only a proxy in the
        // global object's prototype chain can observe the difference. Its
        // `has` trap runs after the computation. Keeping references for all
        // nonlexical globals would slow down loops over top-level `var`
        // bindings by about 50%.
        if let Some(declared) = self.static_global(binding)
            && (declared || reads_first || !self.strict_in(binding.scope))
        {
            return Ok(Reference::Binding(binding));
        }
        self.ir(IrOp::ScopeMakeRef {
            binding,
            store_label: 0,
        });
        Ok(Reference::Dynamic(binding, self.stash_short()?))
    }

    pub(crate) fn reference(
        &mut self,
        id: ExprId,
        reads_first: bool,
        between: Option<ExprId>,
    ) -> Result<Reference> {
        use Opcode::*;
        let node = self.ast().expr(self.unparen(id));
        Ok(match &node.kind {
            Expr::Identifier(name) => {
                return self.reference_name(name, false, reads_first, between);
            }
            Expr::Member { object, key, .. } if self.is_super(*object) => {
                self.super_base(key)?;
                Reference::Super
            }
            Expr::Member { object, key, .. } => {
                self.expression(*object)?;
                match key {
                    Name::Private(i) => {
                        let name = self.private_atom(i)?;
                        self.read(name);
                        Reference::Private(name, self.private_member(name))
                    }
                    _ => {
                        if let Some(name) = self.member_key(key)? {
                            Reference::Field(name)
                        } else {
                            Reference::Element
                        }
                    }
                }
            }
            Expr::Call { .. } => {
                self.expression(id)?;
                self.plain(Drop);
                self.flag(ThrowError, BuiltinAtom::EmptyString.id(), 2);
                Reference::Invalid
            }
            _ => return Err(self.error(node.span, "Expected an assignment target")),
        })
    }

    fn load_reference(&mut self, r: Reference) {
        use Opcode::*;
        match r {
            Reference::Binding(name) => self.ir(IrOp::ScopeGetVar(name)),
            Reference::Dynamic(name, with) => {
                let load = self.label();
                let done = self.label();
                self.get(with);
                self.if_false(load);
                self.plain(Dup2);
                self.plain(Swap);
                self.plain(In);
                self.if_true(load);
                if self.strict_in(name.scope) {
                    self.flag(ThrowError, name.name, 2);
                } else {
                    self.plain(Undefined);
                    self.jump(done);
                }
                self.mark(load);
                self.plain(GetRefValue);
                self.mark(done);
            }
            Reference::Field(atom) => self.named(GetField2, atom),
            Reference::Element => {
                self.plain(ToPropkey2);
                self.plain(Dup2);
                self.plain(GetArrayEl);
            }
            Reference::Super => {
                self.plain(ToPropkey);
                self.plain(Dup3);
                self.plain(GetSuperValue);
            }
            Reference::Private(_, member) => {
                self.plain(Dup2);
                self.get_private(member);
            }
            Reference::Invalid => (),
        }
    }

    fn get_private(&mut self, member: PrivateMember) {
        use Opcode::*;
        if matches!(member, PrivateMember::Accessor { .. }) {
            self.plain(Dup1);
            self.plain(GetPrivateField);
            self.op(CallMethod, Operands::Call(0));
        } else {
            self.plain(GetPrivateField);
        }
    }

    pub(crate) fn store_reference(&mut self, r: Reference, init: bool, keep: bool) {
        use Opcode::*;
        if keep {
            self.plain(match r.width() {
                0 => Dup,
                1 => Insert2,
                2 => Insert3,
                3 => Insert4,
                _ => unreachable!(),
            });
        }
        match r {
            Reference::Binding(name) => self.ir(if init {
                IrOp::ScopePutVarInit(name)
            } else {
                IrOp::ScopePutVar(name)
            }),
            Reference::Dynamic(name, with) => {
                if !self.strict_in(name.scope) {
                    let store = self.label();
                    self.get(with);
                    self.if_false(store);
                    self.plain(Dup3);
                    self.plain(Drop);
                    self.plain(Swap);
                    self.plain(In);
                    self.plain(Drop);
                    self.mark(store);
                }
                self.plain(PutRefValue);
                // The store is the reference's last use.
                self.release_temp(with);
            }
            Reference::Field(name) => self.named(PutField, name),
            Reference::Element => self.plain(PutArrayEl),
            Reference::Super => self.plain(PutSuperValue),
            Reference::Private(_, PrivateMember::Field) => {
                self.plain(Swap);
                self.plain(PutPrivateField);
            }
            Reference::Private(name, PrivateMember::Method) => {
                self.plain(Drop);
                self.plain(GetPrivateField);
                self.plain(Drop);
                self.flag(ThrowError, name, 0);
            }
            Reference::Private(_, PrivateMember::Accessor { setter }) => {
                self.plain(Swap);
                self.plain(Drop);
                self.plain(Swap);
                self.plain(Dup);
                self.read(setter);
                self.plain(GetPrivateField);
                self.plain(Rot3l);
                self.op(CallMethod, Operands::Call(1));
                self.plain(Drop);
            }
            Reference::Invalid => self.plain(Drop),
        }
    }

    fn assignment(&mut self, op: AssignOp, target: PatternId, expr: ExprId) -> Result {
        use AssignOp::*;
        let pattern = &self.ast().pattern(target).kind;
        let (r, name) = match pattern {
            Pattern::Identifier(i) => (
                self.reference_name(i, false, !matches!(op, Assign), Some(expr))?,
                Some(self.atom(&i.name)?),
            ),
            Pattern::Reference(id) => (
                self.reference(*id, !matches!(op, Assign), Some(expr))?,
                None,
            ),
            _ => {
                self.expression(expr)?;
                self.plain(Opcode::Dup);
                self.bind_value(target, false)?;
                return Ok(());
            }
        };
        match op {
            Assign => {
                self.expression_named(expr, name)?;
                self.store_reference(r, false, true);
            }
            And | Or | Nullish => {
                self.load_reference(r);
                let short = self.label();
                let done = self.label();
                self.plain(Opcode::Dup);
                match op {
                    And => self.if_false(short),
                    Or => self.if_true(short),
                    _ => {
                        self.plain(Opcode::IsUndefinedOrNull);
                        self.if_false(short);
                    }
                }
                self.plain(Opcode::Drop);
                self.expression_named(expr, name)?;
                self.store_reference(r, false, true);
                self.jump(done);
                self.mark(short);
                for _ in 0..r.width() {
                    self.plain(Opcode::Nip);
                }
                self.mark(done);
            }
            _ => {
                self.load_reference(r);
                self.expression(expr)?;
                let op = match op {
                    Add => BinaryOp::Add,
                    Sub => BinaryOp::Sub,
                    Mul => BinaryOp::Mul,
                    Div => BinaryOp::Div,
                    Rem => BinaryOp::Rem,
                    Pow => BinaryOp::Pow,
                    Shl => BinaryOp::Shl,
                    Shr => BinaryOp::Shr,
                    UShr => BinaryOp::UShr,
                    BitAnd => BinaryOp::BitAnd,
                    BitXor => BinaryOp::BitXor,
                    BitOr => BinaryOp::BitOr,
                    _ => unreachable!(),
                };
                self.plain(binary(op));
                self.store_reference(r, false, true);
            }
        }
        Ok(())
    }

    fn update(&mut self, op: UpdateOp, id: ExprId, prefix: bool) -> Result {
        use Opcode::*;
        let reference = self.reference(id, true, None)?;
        self.load_reference(reference);
        self.plain(match (prefix, op) {
            (true, UpdateOp::Inc) => Inc,
            (true, UpdateOp::Dec) => Dec,
            (false, UpdateOp::Inc) => PostInc,
            (false, UpdateOp::Dec) => PostDec,
        });
        if prefix {
            self.store_reference(reference, false, true);
        } else {
            self.plain(Swap);
            // The fast tiers turn `x++` on a local, argument, or closure binding into one
            // instruction when its temp is written and read once in the whole function,
            // so only the other references share temps.
            let fused = matches!(reference, Reference::Binding(b) if self.local_binding(b));
            let old = if fused {
                self.stash()?
            } else {
                self.stash_short()?
            };
            self.store_reference(reference, false, false);
            self.get(old);
            if !fused {
                self.release_temp(old);
            }
        }
        Ok(())
    }

    fn yield_expression(&mut self, argument: Option<ExprId>, delegate: bool) -> Result {
        use Opcode::*;
        if let Some(argument) = argument {
            self.expression(argument)?;
        } else {
            self.plain(Undefined);
        }
        let asynchronous = self.kind() == FunctionKind::AsyncGenerator;
        if !delegate {
            if asynchronous {
                self.await_value();
            }
            self.plain(Yield);
            let done = self.label();
            self.if_false(done);
            if asynchronous {
                self.await_value();
            }
            self.return_value()?;
            self.mark(done);
            return Ok(());
        }
        let advance = self.label();
        let yielded = self.label();
        let done = self.label();
        let throwing = self.label();
        let no_return = self.label();
        let no_throw = self.label();
        let missing = self.label();
        self.plain(if asynchronous {
            ForAwaitOfStart
        } else {
            ForOfStart
        });
        self.plain(Drop);
        self.plain(Undefined);
        self.plain(Undefined);
        self.mark(advance);
        self.plain(IteratorNext);
        if asynchronous {
            self.await_value();
        }
        self.plain(CheckObject);
        self.named(GetField2, BuiltinAtom::Done.id());
        self.if_true(done);
        self.mark(yielded);
        if asynchronous {
            self.named(GetField, BuiltinAtom::Value.id());
            self.plain(AsyncYieldStar);
        } else {
            self.plain(YieldStar);
        }
        self.plain(Dup);
        let abrupt = self.label();
        self.if_true(abrupt);
        self.plain(Drop);
        self.jump(advance);
        self.mark(abrupt);
        self.int(2);
        self.plain(StrictEq);
        self.if_true(throwing);
        if asynchronous {
            self.await_value();
        }
        self.unsigned(IteratorCall, 0);
        self.if_true(no_return);
        if asynchronous {
            self.await_value();
        }
        self.plain(CheckObject);
        self.named(GetField2, BuiltinAtom::Done.id());
        self.if_false(yielded);
        self.named(GetField, BuiltinAtom::Value.id());
        self.mark(no_return);
        for _ in 0..3 {
            self.plain(Nip);
        }
        if asynchronous {
            self.await_value();
        }
        self.return_value()?;
        self.mark(throwing);
        self.unsigned(IteratorCall, 1);
        self.if_true(no_throw);
        if asynchronous {
            self.await_value();
        }
        self.plain(CheckObject);
        self.named(GetField2, BuiltinAtom::Done.id());
        self.if_false(yielded);
        self.jump(done);
        self.mark(no_throw);
        self.unsigned(IteratorCall, 2);
        self.if_true(missing);
        if asynchronous {
            self.await_value();
        }
        self.plain(CheckObject);
        self.mark(missing);
        self.flag(ThrowError, BuiltinAtom::EmptyString.id(), 4);
        self.mark(done);
        self.named(GetField, BuiltinAtom::Value.id());
        for _ in 0..3 {
            self.plain(Nip);
        }
        Ok(())
    }
}

pub(crate) fn method_flags(kind: MethodKind) -> u8 {
    match kind {
        MethodKind::Getter => 1,
        MethodKind::Setter => 2,
        _ => 0,
    }
}

/// The text of a BigInt literal's constant, in the literal's radix without
/// separators or leading zeros. A hexadecimal, octal, or binary literal keeps
/// its `0x`, `0o`, or `0b` prefix, so the engine reads it in linear time
/// as it loads the code, where it can be stopped.
fn bigint_constant(digits: &str, radix: u8) -> String {
    let prefix = match radix {
        16 => "0x",
        8 => "0o",
        2 => "0b",
        _ => "",
    };
    let significant = || {
        digits
            .chars()
            .filter(|&c| c != '_')
            .skip_while(|&c| c == '0')
    };
    // The constant is charged by its length, so it holds no spare capacity.
    let len = significant().count().max(1);
    let mut value = String::with_capacity(prefix.len() + len);
    value.push_str(prefix);
    value.extend(significant().map(|c| c.to_ascii_lowercase()));
    if value.len() == prefix.len() {
        value.push('0');
    }
    value
}
