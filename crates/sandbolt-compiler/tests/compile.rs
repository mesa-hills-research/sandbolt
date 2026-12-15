use sandbolt_bytecode::{
    ConstEntry, ExportEntry, FunctionKind, Instruction, Opcode, Operands, ProgramImage,
    verify_image,
};
use sandbolt_compiler::{CompileError, compile_program, compile_source};
use sandbolt_syntax::{ParseGoal, ParseOptions, SourceText};

fn script(text: &str) -> ProgramImage {
    let source = SourceText::from_utf8("example.js", text);
    let image = compile_source(&source, ParseOptions::default())
        .unwrap_or_else(|error| panic!("{error}\n{text}"));
    verify_image(&image).unwrap();
    image
}

fn instructions(image: &ProgramImage, function: usize) -> Vec<Instruction> {
    let mut pc = 0;
    let code = &image.functions[function].code;
    let mut instructions = Vec::new();
    while pc < code.len() {
        let insn = Instruction::decode(code, pc).unwrap();
        instructions.push(insn);
        pc += usize::from(insn.opcode.info().size);
    }
    instructions
}

fn has_op(insns: &[Instruction], expected: Opcode) -> bool {
    insns.iter().any(|insn| insn.opcode == expected)
}

fn hidden_prologue(image: &ProgramImage, function: usize) -> Vec<Opcode> {
    instructions(image, function)
        .into_iter()
        .filter_map(|i| match (i.opcode, i.operands) {
            (Opcode::PushThis, _) | (Opcode::SpecialObject, Operands::Unsigned(2..=4)) => {
                Some(i.opcode)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn dead_hidden_initializers_leave_local_slots_in_place() {
    let image = script("function f() { return 1; } ({ method() { return 2; } });");
    assert_eq!(image.functions[1].var_count, 4);
    assert_eq!(image.functions[2].var_count, 5);
    for (function, result) in [(1, Opcode::Push1), (2, Opcode::Push2)] {
        let ops: Vec<_> = instructions(&image, function)
            .into_iter()
            .map(|i| i.opcode)
            .collect();
        assert_eq!(
            ops,
            [result, Opcode::Return, Opcode::Undefined, Opcode::Return]
        );
    }
}

#[test]
fn hidden_initializers_stay_for_eval_and_debugger() {
    use Opcode::{PushThis, SpecialObject};
    for text in [
        "({ method() { return eval('this'); } });",
        "({ method() { return eval(...['this']); } });",
        "({ method() { return () => eval('this'); } });",
        "({ method() { debugger; } });",
        "({ method() { return () => { debugger; }; } });",
    ] {
        assert_eq!(
            hidden_prologue(&script(text), 1),
            [PushThis, SpecialObject, SpecialObject, SpecialObject],
            "{text}"
        );
    }
}

#[test]
fn hidden_initializers_stay_for_captures_names_and_derived_constructors() {
    use Opcode::{PushThis, SpecialObject};
    for (text, expected) in [
        ("function f() { return () => this; }", vec![PushThis]),
        (
            "function f() { return () => new.target; }",
            vec![SpecialObject],
        ),
        ("(function f() { return f; });", vec![SpecialObject]),
        ("(function f() {});", vec![SpecialObject]),
        (
            "({ method() { return () => super.field; } });",
            vec![PushThis, SpecialObject],
        ),
        (
            "class C extends Object { constructor() { return {}; } }",
            vec![SpecialObject, SpecialObject, SpecialObject],
        ),
    ] {
        assert_eq!(hidden_prologue(&script(text), 1), expected, "{text}");
    }
}

#[test]
fn scopes_after_u16_max_keep_their_bindings_and_parent() {
    let text = format!(
        "function f() {{ {} {{ let x = 41; {{ return eval('x + 1'); }} }} }}",
        "{;}".repeat(66_000),
    );
    let source = SourceText::from_utf8("example.js", &text);
    let options = ParseOptions::default().with_max_bytes(128 * 1024 * 1024);
    let image = compile_source(&source, options).unwrap();
    verify_image(&image).unwrap();
    let function = &image.functions[1];
    let inner = function.scopes.last().unwrap();
    let outer = inner.parent.unwrap() as usize;
    assert!(outer > usize::from(u16::MAX));
    assert!(
        function
            .vars
            .iter()
            .any(|var| var.scope_level as usize == outer)
    );
    let small = script("function f() { { let x = 41; { return eval('x + 1'); } } }");
    assert_eq!(function.code, small.functions[1].code);
    let bytes = sandbolt_bytecode::encode_image(&image).unwrap();
    assert_eq!(sandbolt_bytecode::decode_image(&bytes).unwrap(), image);
}

#[test]
fn only_small_dense_primitive_literals_use_nonempty_array_from() {
    for (source, count) in [
        ("[(1), 'a', true, null, 2n];", 5),
        ("[0,1,2,3,4,5,6,7,8,9];", 10),
        ("[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15];", 16),
        ("[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16];", 0),
        ("[1, , 3];", 0),
        ("[1, ...values, 3];", 0),
        ("[1, fn(), 3];", 0),
        ("[1, variable, 3];", 0),
        ("[1, /x/, 3];", 0),
    ] {
        let image = script(source);
        let insns = instructions(&image, 0);
        let array = insns
            .iter()
            .find(|i| i.opcode == Opcode::ArrayFrom)
            .unwrap();
        assert_eq!(array.operands, Operands::Call(count), "{source}");
        assert_eq!(
            has_op(&insns, Opcode::DefineArrayEl),
            count == 0,
            "{source}"
        );
        if count != 0 {
            assert_eq!(image.functions[0].stack_size, count);
        }
    }
}

#[test]
fn computed_reference_order() {
    for (js, before_value, after_value, conversions) in [
        (
            "obj[key()] = rhs()",
            Opcode::CallMethod,
            Opcode::PutArrayEl,
            0,
        ),
        (
            "obj[key()] += rhs()",
            Opcode::GetArrayEl,
            Opcode::PutArrayEl,
            0,
        ),
        (
            "({ [sourceKey()]: obj[targetKey()] = rhs() } = source)",
            Opcode::GetArrayEl,
            Opcode::PutArrayEl,
            1,
        ),
        (
            "[obj[targetKey()] = rhs()] = source",
            Opcode::ForOfNext,
            Opcode::PutArrayEl,
            0,
        ),
        (
            "({ [key()]: rhs() })",
            Opcode::ToPropkey,
            Opcode::DefineArrayEl,
            1,
        ),
    ] {
        let image = script(js);
        let insns = instructions(&image, 0);
        let rhs = insns
            .iter()
            .enumerate()
            .filter(|(_, i)| i.opcode == Opcode::CallMethod)
            .map(|(idx, _)| idx)
            .next_back()
            .unwrap();
        assert!(has_op(&insns[..rhs], before_value), "{js}");
        assert!(has_op(&insns[rhs + 1..], after_value), "{js}");
        assert_eq!(
            insns
                .iter()
                .filter(|i| i.opcode == Opcode::ToPropkey)
                .count(),
            conversions,
            "{js}"
        );
    }
}

#[test]
fn super_reference_reads_the_base_after_evaluating_the_key() {
    let image = script(
        "class Child extends Parent { m() { super[key()] = rhs(); delete super[other()]; } }",
    );
    let method = instructions(&image, 2);
    let events: Vec<_> = method
        .iter()
        .map(|i| i.opcode)
        .filter(|op| {
            matches!(
                op,
                Opcode::CallMethod
                    | Opcode::GetSuper
                    | Opcode::PutSuperValue
                    | Opcode::ToPropkey
                    | Opcode::ThrowError
            )
        })
        .collect();
    assert_eq!(
        events,
        [
            Opcode::CallMethod,
            Opcode::GetSuper,
            Opcode::CallMethod,
            Opcode::PutSuperValue,
            Opcode::CallMethod,
            Opcode::GetSuper,
            Opcode::ThrowError
        ]
    );
}

#[test]
fn literal_holes_and_prototype_setters() {
    let image = script("[,,]; ({__proto__: function(){}, ['__proto__']: 1});");
    let entry = instructions(&image, 0);
    assert!(entry.iter().any(|i| matches!(i, Instruction { opcode: Opcode::PutField, operands: Operands::Atom(a) } if *a == sandbolt_bytecode::BuiltinAtom::Length.id())));
    assert!(has_op(&entry, Opcode::SetProto));
    assert!(has_op(&entry, Opcode::DefineArrayEl));
    assert_eq!(
        image.functions[1].name,
        sandbolt_bytecode::BuiltinAtom::EmptyString.id()
    );
}

#[test]
fn class_private_initializer_order_is_stable() {
    let js = "class C { get #x() {} get #y() {} get #z() {} }";
    let expected = script(js);
    for _ in 0..8 {
        assert!(
            script(js) == expected,
            "Class bytes changed between compilations"
        );
    }
}

#[test]
fn constructor_fields_run_before_parameter_defaults() {
    let image = script("class C { field = markField(); constructor(a = markParameter()) {} }");
    let constructor = instructions(&image, 1);
    let calls: Vec<_> = constructor
        .iter()
        .enumerate()
        .filter(|(_, i)| i.opcode == Opcode::CallMethod)
        .map(|(pc, _)| pc)
        .collect();
    let default_branch = constructor
        .iter()
        .position(|i| i.opcode == Opcode::IsUndefined)
        .unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0] < default_branch && default_branch < calls[1]);
}

#[test]
fn body_var_starts_with_the_matching_parameter_value() {
    let image = script("function f(x = 3) { var x; return x; }");
    let function = &image.functions[1];
    let arg_name = function.vars.iter().find(|var| matches!(image.atom(var.name), Some(sandbolt_bytecode::AtomName::Dynamic(sandbolt_bytecode::ConstString::Latin1(s))) if s == b"x")).unwrap().name;
    let locals: Vec<_> = function
        .vars
        .iter()
        .skip(usize::from(function.arg_count))
        .enumerate()
        .filter(|(_, var)| var.name == arg_name)
        .map(|(i, _)| i as u16)
        .collect();
    let [parameter, body] = locals.as_slice() else {
        panic!("Expected one parameter and one body variable")
    };
    let insns = instructions(&image, 1);
    assert!(
        insns
            .windows(2)
            .any(|ops| ops[0].opcode == Opcode::GetLocCheck
                && ops[0].operands == Operands::Local(*parameter)
                && ops[1].opcode.info().name.starts_with("put_loc")
                && ops[1].operands == Operands::Local(*body))
    );
}

#[test]
fn private_names_do_not_probe_with_environments() {
    let image = script("with (proxy) { class C { #x; [#x in {}](){} } }");
    let entry = instructions(&image, 0);
    assert!(has_op(&entry, Opcode::PrivateIn));
    assert!(!has_op(&entry, Opcode::WithGetVar));
}

#[test]
fn sloppy_call_target_throws_before_rhs() {
    let image = script("left() = rhs();");
    let insns = instructions(&image, 0);
    let error = insns
        .iter()
        .position(|i| {
            matches!(
                i,
                Instruction {
                    opcode: Opcode::ThrowError,
                    operands: Operands::AtomU8(_, 2)
                }
            )
        })
        .unwrap();
    assert_eq!(
        insns[..error]
            .iter()
            .filter(|i| i.opcode == Opcode::CallMethod)
            .count(),
        1
    );
    assert_eq!(
        insns[error + 1..]
            .iter()
            .filter(|i| i.opcode == Opcode::CallMethod)
            .count(),
        1
    );
}

#[test]
fn closures_eval_with_and_per_iteration_cells() {
    let image = script(
        "function outer(a) { let x; { const y = 1; return () => () => [a, x, y, arguments, eval('x')]; } } for (let i = 0; i < 3; i++) { (() => i); } with (obj) { p += val; p(); }",
    );
    assert!(image.functions.iter().any(|f| f.closure_vars.len() > 2));
    let ops = instructions(&image, 0);
    assert!(has_op(&ops, Opcode::CloseLoc));
    assert!(has_op(&ops, Opcode::WithMakeRef));
    assert!(has_op(&ops, Opcode::WithGetRef));
    assert!(
        image
            .functions
            .iter()
            .enumerate()
            .any(|(i, _)| has_op(&instructions(&image, i), Opcode::Eval))
    );
}

#[test]
fn arguments_are_created_only_when_the_binding_can_be_observed() {
    for (function, expected) in [
        ("function f(a) { return a; }", false),
        ("function f(a) { return arguments[0]; }", true),
        ("function f(a) { return () => arguments[0]; }", true),
        ("function f(a) { return eval('arguments[0]'); }", true),
        ("function f(a) { return () => eval('arguments[0]'); }", true),
        ("function f(a = arguments[1]) { return a; }", true),
    ] {
        let image = script(function);
        let arguments = instructions(&image, 1).iter().any(|i| {
            matches!(
                i,
                Instruction {
                    opcode: Opcode::SpecialObject,
                    operands: Operands::Unsigned(0 | 1)
                }
            )
        });
        assert_eq!(arguments, expected, "{function}");
    }
}

#[test]
fn eval_created_variables_participate_in_outer_name_lookup() {
    let image = script(
        "function outer() { let x = 1; return function inner() { eval('var x = 2'); return x; }; }",
    );
    let inner = instructions(&image, 2);
    assert!(inner.iter().any(|i| matches!(
        i,
        Instruction {
            opcode: Opcode::SpecialObject,
            operands: Operands::Unsigned(5)
        }
    )));
    assert!(inner.iter().any(|i| matches!(
        i,
        Instruction {
            opcode: Opcode::WithGetVar,
            operands: Operands::AtomJumpU8(_, _, 0)
        }
    )));
    assert!(has_op(&inner, Opcode::GetVarRefCheck));
}

#[test]
fn scope_reentry_detaches_captures_after_throw() {
    let image = script(
        "let saved = []; for (let i = 0; i < 2; i++) { try { let x = i; saved.push(() => x); throw i; } catch {} }",
    );
    let entry = instructions(&image, 0);
    let capture = image.functions[1].closure_vars[0].index;
    let reset = entry
        .iter()
        .position(|i| {
            i.opcode == Opcode::SetLocUninitialized && i.operands == Operands::Local(capture)
        })
        .unwrap();
    assert_eq!(
        entry[reset - 1],
        Instruction {
            opcode: Opcode::CloseLoc,
            operands: Operands::Local(capture)
        }
    );
}

#[test]
fn with_assignment_rechecks_the_chosen_environment() {
    let image = script("with (proxy) { p += f(); }");
    let entry = instructions(&image, 0);
    let call = entry
        .iter()
        .position(|i| i.opcode == Opcode::CallMethod)
        .unwrap();
    assert!(has_op(&entry[..call], Opcode::WithMakeRef));
    assert!(has_op(&entry[..call], Opcode::In));
    assert!(has_op(&entry[call + 1..], Opcode::In));
    assert!(has_op(&entry[call + 1..], Opcode::PutRefValue));
}

#[test]
fn references_and_optional_calls_keep_receivers() {
    let image = script(
        "a?.b(); a.b?.(); (a?.b)(); delete a?.[key()]; x &&= f(); y ||= z; x ??= g(); x ?? y;",
    );
    let ops = instructions(&image, 0);
    assert!(
        ops.iter()
            .filter(|i| i.opcode == Opcode::CallMethod)
            .count()
            >= 3
    );
    assert!(has_op(&ops, Opcode::IsUndefinedOrNull));
    assert!(has_op(&ops, Opcode::Delete));
}

#[test]
fn loop_and_finally_control_stack() {
    let image = script(
        "function f() { outer: for (const x of values) { try { for (const y of x) { if (y) continue outer; return y; } } catch ({message}) { use(message); } finally { clean(); } } } 1; try { 2; } finally { 3; }",
    );
    let ops = instructions(&image, 1);
    for op in [
        Opcode::Catch,
        Opcode::Gosub,
        Opcode::Ret,
        Opcode::IteratorClose,
        Opcode::ForOfNext,
    ] {
        assert!(has_op(&ops, op), "{op:?}");
    }
}

#[test]
fn using_and_async_using_control_stack() {
    let image = script(
        "function f() { { using a = make(), b = make(); if (flag) return a; throw b; } } async function g() { await using a = await make(); for await (await using x of stream) { if (x) continue; return a; } }",
    );
    assert!(has_op(&instructions(&image, 1), Opcode::UsingDispose));
    assert!(has_op(&instructions(&image, 2), Opcode::UsingDisposeAsync));
    assert!(has_op(&instructions(&image, 2), Opcode::UsingDisposeMerge));
}

#[test]
fn classes_have_constructor_source_and_initializers() {
    let text = "let T = class extends Base { [field()] = 1; #x; get #y() { return this.#x; } set #y(v) { this.#x = v; } constructor(v) { super(v); this.#y = v; } m() { return super[method()]() ?? (#x in this); } static { this.t = 1; } };";
    let image = script(text);
    assert!(has_op(&instructions(&image, 0), Opcode::DefineClass));
    let ctor = image
        .functions
        .iter()
        .find(|f| f.flags.is_derived_class_constructor)
        .unwrap();
    assert_eq!(
        &text[ctor.debug.source_start as usize..ctor.debug.source_end as usize],
        &text[8..text.len() - 1]
    );
    assert_eq!(ctor.defined_arg_count, 1);
    assert!(
        image
            .functions
            .iter()
            .enumerate()
            .any(|(i, _)| has_op(&instructions(&image, i), Opcode::DefinePrivateField))
    );
}

#[test]
fn templates_generators_and_names() {
    let image = script(
        "let fn = (a, {b}, c = 1, ...d) => a; function* gen() { yield 1; yield* items; } async function* agen() { yield await p; yield* stream; } obj.tag`a${f()}b`; `${first()}${second()}`;",
    );
    assert_eq!(image.functions[2].kind, Some(FunctionKind::AsyncGenerator));
    let arrow = image.functions.iter().find(|f| f.arg_count == 4).unwrap();
    assert_eq!(arrow.defined_arg_count, 2);
    let entry = &image.functions[0];
    assert!(
        entry
            .constants
            .iter()
            .any(|c| matches!(c, ConstEntry::TemplateObject(t) if t.raw.len() == 2))
    );
    assert!(
        image
            .functions
            .iter()
            .enumerate()
            .any(|(i, _)| has_op(&instructions(&image, i), Opcode::YieldStar))
    );
}

#[test]
fn module_imports_exports_and_top_level_await() {
    let source = SourceText::from_utf8(
        "example.mjs",
        "import data from './data' with { type: 'json' }; export {data}; export * from './more'; export * as ns from './ns'; export default () => data; export const settled = await import('./later'); await using value = acquire(); import.meta;",
    );
    let image = compile_source(
        &source,
        ParseOptions::default().with_goal(ParseGoal::Module),
    )
    .unwrap();
    verify_image(&image).unwrap();
    let module = &image.modules[0];
    assert_eq!(module.exports.len(), 5);
    assert_eq!(module.imports.len(), 1);
    assert_eq!(module.requested_modules.len(), 3);
    assert_eq!(module.requested_modules[0].attributes.len(), 1);
    assert!(module.has_top_level_await);
    assert!(has_op(&instructions(&image, 0), Opcode::Await));
}

#[test]
fn suspended_expression_operands_are_unwound_before_cleanup() {
    let image = script(
        "function* g() { try { obj.foo = yield; } finally { return 1; } } async function* f() { for await ([[x[yield]]] of list) {} }",
    );
    assert!(has_op(&instructions(&image, 1), Opcode::NipCatch));
    assert!(has_op(&instructions(&image, 2), Opcode::IteratorClose));
}

#[test]
fn sloppy_block_function_has_a_variable_environment_mirror() {
    let image = script("if (go) { function f() {} } f(); { let h; { function h() {} } }");
    let entry = instructions(&image, 0);
    assert!(entry.iter().any(|i| matches!(
        i,
        Instruction {
            opcode: Opcode::PutVar,
            ..
        }
    )));
    assert_eq!(
        entry
            .iter()
            .filter(|i| i.opcode == Opcode::DefineVar)
            .count(),
        1
    );
}

#[test]
fn source_map_and_compilation_limits() {
    let text = "// α\nlet f = function /* name */ (a, b = 2) { return a; };\nf(1);";
    let image = script(text);
    let nested = &image.functions[1];
    assert_eq!(nested.defined_arg_count, 1);
    let source = SourceText::from_utf8("example.js", text);
    assert_eq!(source.line_col(nested.debug.source_start), (2, 9));
    assert_eq!(
        source.slice(sandbolt_syntax::Span::new(
            nested.debug.source_start,
            nested.debug.source_end
        )),
        b"function /* name */ (a, b = 2) { return a; }"
    );
    assert!(matches!(
        compile_source(&source, ParseOptions::default().with_max_bytes(1)),
        Err(CompileError::OutOfMemory)
    ));
    assert!(matches!(
        compile_source(&source, ParseOptions::default().with_max_depth(1)),
        Err(CompileError::StackOverflow)
    ));
}

#[test]
fn short_forms_encode_and_verify() {
    let image = script("function f(a) { if (a) return 24; return 0; }");
    let ops = instructions(&image, 1);
    for op in [
        Opcode::GetArg0,
        Opcode::PushI8,
        Opcode::Push0,
        Opcode::IfFalse8,
    ] {
        assert!(has_op(&ops, op), "{op:?}");
    }
    for f in &image.functions {
        assert_eq!(
            f.stack_size,
            sandbolt_bytecode::compute_stack_size(f).unwrap()
        );
    }
}

/// Counts `tail_call` and `tail_call_method` instructions in a function. In
/// strict code, also counts spread and `eval` calls immediately followed by
/// `return`.
fn tail_calls(image: &ProgramImage, function: usize) -> usize {
    let strict = image.functions[function].strict;
    let insns = instructions(image, function);
    insns
        .iter()
        .zip(insns.iter().skip(1).map(Some).chain([None]))
        .filter(|(insn, next)| match insn.opcode {
            Opcode::TailCall | Opcode::TailCallMethod => true,
            Opcode::Apply | Opcode::Eval | Opcode::ApplyEval => {
                strict && next.is_some_and(|next| next.opcode == Opcode::Return)
            }
            _ => false,
        })
        .count()
}

#[test]
fn strict_calls_in_tail_position_are_marked() {
    for (text, expected) in [
        ("function f() { 'use strict'; return g(); }", 1),
        ("function f() { 'use strict'; return o.m(1, 2); }", 1),
        ("function f() { 'use strict'; return o?.m(); }", 1),
        ("function f() { 'use strict'; return g?.(); }", 1),
        ("function f() { 'use strict'; return (a, g()); }", 1),
        ("function f() { 'use strict'; return (g()); }", 1),
        ("function f() { 'use strict'; return a ? g() : o.h(); }", 2),
        ("function f() { 'use strict'; return a && g() || h(); }", 1),
        ("function f() { 'use strict'; return a || g(); }", 1),
        ("function f() { 'use strict'; return a ?? g(); }", 1),
        ("function f() { 'use strict'; return g`x${1}`; }", 1),
        ("function f() { 'use strict'; return o.g`x`; }", 1),
        ("function f() { 'use strict'; return g(...a); }", 1),
        ("function f() { 'use strict'; return o.m(...a); }", 1),
        ("function f() { 'use strict'; return eval(x); }", 1),
        ("function f() { 'use strict'; return eval(...x); }", 1),
        (
            "function f() { 'use strict'; return a ? eval(x) : g(...a); }",
            2,
        ),
        ("var f = () => { 'use strict'; return g(); }", 1),
        ("var f = (x) => { 'use strict'; return x => g(x); }", 1),
        ("'use strict'; var f = x => g(x);", 1),
        ("'use strict'; var f = x => x ? g() : h(...x);", 2),
        (
            "function f() { 'use strict'; try { } catch { return g(); } }",
            1,
        ),
        (
            "function f() { 'use strict'; try { } finally { return g(); } }",
            1,
        ),
        (
            "function f() { 'use strict'; try { } catch { } finally { return g(); } }",
            1,
        ),
        (
            "function f() { 'use strict'; for (var k in o) return g(k); }",
            1,
        ),
        (
            "function f() { 'use strict'; for (let i = 0; ; ) { let j = () => i; return g(j); } }",
            1,
        ),
        (
            "function f() { 'use strict'; while (a) { do { return g(); } while (b); } }",
            1,
        ),
        (
            "function f() { 'use strict'; switch (a) { case 1: return g(); default: return h(); } }",
            2,
        ),
        (
            "function f() { 'use strict'; l: { if (a) return g(); else return h(); } }",
            2,
        ),
        (
            "'use strict'; var o = { m() { return super.m(); }, get g() { return h(); } };",
            2,
        ),
        (
            "'use strict'; class C { m() { return this.#p(); } #p() { return super.m(); } }",
            2,
        ),
        ("class C { constructor() { return g(); } }", 1),
        (
            "class B extends A { constructor() { super(); return g(...args); } }",
            1,
        ),
        // Not in tail position, or not a call that may be one.
        ("function f() { return g(); }", 0),
        ("function f() { return g(...a); }", 0),
        ("function f() { return eval(x); }", 0),
        ("function f() { 'use strict'; return g() + 1; }", 0),
        ("function f() { 'use strict'; return [g()]; }", 0),
        ("function f() { 'use strict'; return new G(); }", 0),
        ("function f() { 'use strict'; return o.m().n; }", 0),
        ("function f() { 'use strict'; return o?.m().n; }", 0),
        ("function f() { 'use strict'; return x = g(); }", 0),
        ("function f() { 'use strict'; return typeof g(); }", 0),
        ("function f() { 'use strict'; return import(g()); }", 0),
        ("function f() { 'use strict'; g(); }", 0),
        (
            "function f() { 'use strict'; try { return g(); } catch { } }",
            0,
        ),
        (
            "function f() { 'use strict'; try { return g(); } finally { } }",
            0,
        ),
        (
            "function f() { 'use strict'; try { } catch { return g(); } finally { } }",
            0,
        ),
        (
            "function f() { 'use strict'; for (const x of o) return g(x); }",
            0,
        ),
        (
            "function f() { 'use strict'; { using r = g(); return h(); } }",
            0,
        ),
        ("async function f() { 'use strict'; return g(); }", 0),
        ("function* f() { 'use strict'; return g(); }", 0),
        ("async function* f() { 'use strict'; return g(); }", 0),
        ("'use strict'; var f = async () => g();", 0),
        (
            "'use strict'; class B extends A { constructor() { return super(); } }",
            0,
        ),
    ] {
        let image = script(text);
        let marked: usize = (1..image.functions.len())
            .map(|function| tail_calls(&image, function))
            .sum();
        assert_eq!(marked, expected, "{text}");
        assert_eq!(tail_calls(&image, 0), 0, "{text}");
    }
}

#[test]
fn generated_eval_code_reuses_short_lived_temps() {
    // Each dynamic reference and each postfix update of one needs a hidden temp,
    // so without reuse these exceed the 65,535 locals a frame can have.
    let mut text = String::from("var t = 0;");
    for i in 0..70_000 {
        text.push_str(&format!(" t++; x{i} = {i}; c += (d = 1);"));
    }
    let source = SourceText::from_utf8("eval.js", &text);
    let goal = ParseGoal::DirectEval {
        allow_new_target: false,
        allow_super_property: false,
        allow_super_call: false,
        in_class_field_init: false,
        in_with: false,
    };
    let image = compile_source(
        &source,
        ParseOptions::default()
            .with_goal(goal)
            .with_max_bytes(usize::MAX),
    )
    .unwrap();
    verify_image(&image).unwrap();
    assert!(
        image.functions[0].var_count < 16,
        "{}",
        image.functions[0].var_count
    );
}

#[test]
fn postfix_updates_of_locals_keep_a_temp_each() {
    // The fast tiers fuse `x++` on a binding in a frame slot when its temp is
    // written and read once in the whole function.
    let image = script("function f(a) { let i = 0; let j = 0; i++; j++; a--; return i + j + a; }");
    let ops = instructions(&image, 1);
    let temps: Vec<u16> = ops
        .windows(3)
        .filter_map(|w| match (w[0].opcode, w[1].opcode, w[2].operands) {
            (Opcode::PostInc | Opcode::PostDec, Opcode::Swap, Operands::Local(n)) => Some(n),
            _ => None,
        })
        .collect();
    assert_eq!(temps.len(), 3);
    for &temp in &temps {
        let uses = ops
            .iter()
            .filter(|i| i.operands == Operands::Local(temp))
            .count();
        assert_eq!(uses, 2, "temp {temp}");
    }
}

#[test]
fn bigint_literals_keep_their_radix_in_constants() {
    // Converting a hexadecimal literal to decimal at compile time takes
    // quadratic time in its length. Keep the original digits for long
    // literals.
    let digits = "f".repeat(1000);
    let image = script(&format!(
        "x = [0x{digits}n, 0X1_0000_0000n, 0o0_777_777_777_777n, 0b1{}n, 12345678901n,
              0xffn, 0o17n, 0b0_101n, 0x7fffffffn, 0x80000000n, 0n, 0x0n,
              0x0000_0000_0002_0000_0000n];",
        "0".repeat(40)
    ));
    let constants: Vec<&str> = image.functions[0]
        .constants
        .iter()
        .filter_map(|c| match c {
            ConstEntry::BigInt(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        constants,
        [
            format!("0x{digits}").as_str(),
            "0x100000000",
            "0o777777777777",
            &format!("0b1{}", "0".repeat(40)),
            "12345678901",
            "0x80000000",
            "0x200000000",
        ]
    );
    // A constant is charged by its length, so it keeps no spare capacity.
    for text in image.functions[0].constants.iter().filter_map(|c| match c {
        ConstEntry::BigInt(text) => Some(text),
        _ => None,
    }) {
        assert_eq!(text.capacity(), text.len(), "{text}");
    }
    let small: Vec<i32> = instructions(&image, 0)
        .iter()
        .filter_map(|i| match (i.opcode, i.operands) {
            (Opcode::PushBigintI32, Operands::Signed(n)) => Some(n),
            _ => None,
        })
        .collect();
    assert_eq!(small, [255, 15, 5, i32::MAX, 0, 0]);
}

#[allow(
    clippy::field_reassign_with_default,
    reason = "a literal can't name the fields of a non-exhaustive ParseOptions"
)]
fn module(text: &str) -> ProgramImage {
    let source = SourceText::from_utf8("example.mjs", text);
    let mut options = ParseOptions::default();
    options.goal = ParseGoal::Module;
    options.max_bytes = usize::MAX;
    let image = compile_source(&source, options).unwrap();
    verify_image(&image).unwrap();
    image
}

#[test]
fn module_requests_are_shared_by_specifier_and_attributes() {
    let image = module(
        "import a from 'm'; import b from 'm' with { k: 'v' };
         import { c } from 'm' with { k: 'v' }; import * as d from 'm' with { k: 'w' };
         import e from 'n'; export * from 'm'; export { x } from 'n' with { k: 'v' };
         export { a, c as cc, d }; export * from 'n';",
    );
    let module = &image.modules[0];
    assert_eq!(module.requested_modules.len(), 5);
    let requests: Vec<u32> = module.imports.iter().map(|i| i.requested_module).collect();
    assert_eq!(requests, [0, 1, 1, 2, 3]);
    let exports: Vec<(Option<u32>, bool)> = module
        .exports
        .iter()
        .map(|export| match export {
            ExportEntry::Indirect {
                requested_module,
                import_name,
                ..
            } => (Some(*requested_module), import_name.is_some()),
            ExportEntry::Star { requested_module } => (Some(*requested_module), false),
            ExportEntry::Local { .. } => (None, false),
        })
        .collect();
    assert_eq!(
        exports,
        [
            (Some(0), false),
            (Some(4), true),
            (Some(0), true),
            (Some(1), true),
            (None, false),
            (Some(3), false),
        ]
    );
}

#[test]
fn module_requests_compile_in_linear_time() {
    // The compiler looks up each module request and each re-export of an
    // imported binding instead of scanning earlier entries. With 16 times
    // as many imports, compile time grows by a factor of about 16, not 256.
    let time = |n: usize| {
        let text: String = (0..n)
            .map(|i| {
                format!("import {{ a{i} }} from 'm' with {{ k{i}: 'v' }}; export {{ a{i} }};\n")
            })
            .collect();
        (0..3)
            .map(|_| {
                let start = std::time::Instant::now();
                module(&text);
                start.elapsed()
            })
            .min()
            .unwrap()
    };
    let small = time(1000);
    let large = time(16000);
    assert!(large < small * 48, "{small:?} then {large:?}");
}

#[test]
fn nested_function_declarations_count_toward_the_depth_limit() {
    let text = "function f(){".repeat(64) + &"}".repeat(64);
    let source = SourceText::from_utf8("example.js", &text);
    let program = sandbolt_syntax::parse(&source, ParseOptions::default()).unwrap();
    let shallow = ParseOptions::default().with_max_depth(32);
    assert!(matches!(
        compile_program(&source, &program, shallow),
        Err(CompileError::StackOverflow)
    ));
    assert!(compile_program(&source, &program, ParseOptions::default()).is_ok());
}

#[test]
fn a_compile_too_deep_for_the_callers_stack_runs_on_a_thread() {
    let nest = |open: &str, middle: &str, close: &str, n: usize| {
        format!("x={}{middle}{}", open.repeat(n), close.repeat(n))
    };
    let small = ParseOptions::default().with_native_stack(16 * 1024);
    for text in [nest("(", "1", ")", 400), nest("", "1", "+1", 400)] {
        let source = SourceText::from_utf8("example.js", &text);
        verify_image(&compile_source(&source, small).unwrap()).unwrap();
    }
    // The thread has room for each level of the costliest forms, optimized
    // or not, up to the depth limit.
    let opts = ParseOptions::default().with_max_depth(256);
    for (open, close) in [("{[", "]:1}"), ("class{f=", "}"), ("`${", "}`")] {
        let source = SourceText::from_utf8("example.js", &nest(open, "1", close, 250));
        assert!(compile_source(&source, opts).is_ok(), "{open}");
        let source = SourceText::from_utf8("example.js", &nest(open, "1", close, 300));
        assert!(
            matches!(
                compile_source(&source, opts),
                Err(CompileError::StackOverflow)
            ),
            "{open}"
        );
    }
}

#[test]
fn chains_to_the_left_and_else_ifs_compile_at_any_length() {
    let options = ParseOptions::default().with_max_depth(16);
    for text in [
        format!("x=1{}", "+1".repeat(5000)),
        format!("x=a{}", "&&a||a".repeat(5000)),
        format!("x=a{}", "??a".repeat(5000)),
        format!("x='a'{}", "+x".repeat(5000)),
        format!("if(a){{}}{}else{{}}", "else if(a){}".repeat(5000)),
        format!(
            "if(a)var v0;{}",
            (1..5000)
                .map(|i| format!("else if(a)var v{i};"))
                .collect::<String>()
        ),
        format!(
            "'use strict'; function f(a) {{ return a{} }}",
            "&&a(a)||a(a)".repeat(5000)
        ),
        format!(
            "class C {{ #x; m(o) {{ return #x in o{} }} }}",
            "&&#x in o".repeat(5000)
        ),
    ] {
        let source = SourceText::from_utf8("example.js", &text);
        let image =
            compile_source(&source, options).unwrap_or_else(|e| panic!("{}: {e}", &text[..20]));
        verify_image(&image).unwrap();
    }
}
