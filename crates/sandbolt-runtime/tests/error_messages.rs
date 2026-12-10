use sandbolt_runtime::embed::{Engine, EngineError};

fn eval_error(source: &str) -> String {
    let mut engine = Engine::new().expect("engine");
    match engine.run(source) {
        Err(EngineError::Thrown(exception)) => exception.to_string(),
        Ok(value) => panic!("expected error for `{source}`, got value `{value:?}`"),
        Err(other) => panic!("expected thrown error for `{source}`, got `{other:?}`"),
    }
}

#[test]
fn undeclared_and_tdz_bindings_name_the_identifier() {
    for (source, expected) in [
        (
            "undeclared + 1",
            "ReferenceError: undeclared is not defined",
        ),
        ("undeclared()", "ReferenceError: undeclared is not defined"),
        (
            "'use strict'; undeclared = 1",
            "ReferenceError: undeclared is not defined",
        ),
        ("undeclared++", "ReferenceError: undeclared is not defined"),
        ("undeclared.a", "ReferenceError: undeclared is not defined"),
        (
            "(() => { let x = x; })()",
            "ReferenceError: x is not initialized",
        ),
        (
            "(() => { x = 1; let x = 2; })()",
            "ReferenceError: x is not initialized",
        ),
        (
            "(() => { const f = () => y; f(); let y = 1; })()",
            "ReferenceError: y is not initialized",
        ),
        (
            "(() => { const f = () => { y = 1; }; f(); let y = 2; })()",
            "ReferenceError: y is not initialized",
        ),
        (
            "(() => { x = 1; const x = 2; })()",
            "ReferenceError: x is not initialized",
        ),
        (
            "class A {} class B extends A { constructor() { this.a = 1; } } new B();",
            "ReferenceError: this is not initialized",
        ),
        (
            "class A {} class B extends A { constructor() { super(); super(); } } new B();",
            "ReferenceError: 'this' can be initialized only once",
        ),
        (
            "class A {} class B extends A { constructor() { (() => super())(); (() => super())(); } } new B();",
            "ReferenceError: 'this' can be initialized only once",
        ),
    ] {
        assert_eq!(eval_error(source), expected, "{source}");
    }
}

#[test]
fn global_redeclaration_and_constant_writes_name_the_binding() {
    let mut engine = Engine::new().expect("engine");
    engine.run("let taken = 1;").expect("initial script");
    let err = engine.run("let taken = 2;").unwrap_err();
    match err {
        EngineError::Thrown(exception) => {
            assert_eq!(
                exception.to_string(),
                "SyntaxError: redeclaration of 'taken'"
            );
        }
        other => panic!("expected thrown error, got {other:?}"),
    }

    for (source, expected) in [
        ("const x = 1; x = 2;", "TypeError: 'x' is read-only"),
        (
            "(() => { const x = 1; x = 2; })()",
            "TypeError: 'x' is read-only",
        ),
        ("const x = 1; x++;", "TypeError: 'x' is read-only"),
        ("const x = 1; x += 2;", "TypeError: 'x' is read-only"),
        ("const x = 1; [x] = [2];", "TypeError: 'x' is read-only"),
        (
            "const c = 1; (() => { c = 2; })();",
            "TypeError: 'c' is read-only",
        ),
        (
            "for (const x of [1]) { x = 2; }",
            "TypeError: 'x' is read-only",
        ),
    ] {
        assert_eq!(eval_error(source), expected, "{source}");
    }
}

#[test]
fn non_callable_and_property_errors_name_the_cause() {
    for (source, expected) in [
        ("undefined()", "TypeError: not a function"),
        ("null()", "TypeError: not a function"),
        ("(42)()", "TypeError: not a function"),
        ("({}.missing)()", "TypeError: not a function"),
        ("const obj = {}; obj.missing()", "TypeError: not a function"),
        ("const obj = { f: 1 }; obj.f()", "TypeError: not a function"),
        ("[1, 2][0]()", "TypeError: not a function"),
        (
            "undefined.foo",
            "TypeError: cannot read property 'foo' of undefined",
        ),
        ("null.foo", "TypeError: cannot read property 'foo' of null"),
        (
            "undefined.foo = 1",
            "TypeError: cannot set property 'foo' of undefined",
        ),
        (
            "null.foo = 1",
            "TypeError: cannot set property 'foo' of null",
        ),
        ("null[0] = 1", "TypeError: cannot set property '0' of null"),
        (
            "delete undefined.foo",
            "TypeError: Cannot convert undefined or null to object",
        ),
        (
            "delete null.foo",
            "TypeError: Cannot convert undefined or null to object",
        ),
        (
            "const { a } = null;",
            "TypeError: Cannot convert undefined or null to object",
        ),
        (
            "Object.keys(undefined)",
            "TypeError: Cannot convert undefined or null to object",
        ),
        (
            "'use strict'; const o = Object.freeze({ a: 1 }); o.a = 2;",
            "TypeError: 'a' is read-only",
        ),
        (
            "'use strict'; const o = Object.preventExtensions({}); o.a = 1;",
            "TypeError: object is not extensible",
        ),
        (
            "'use strict'; const o = { get a() { return 1; } }; o.a = 2;",
            "TypeError: no setter for property",
        ),
        (
            "'use strict'; const o = Object.freeze({ a: 1 }); delete o.a;",
            "TypeError: could not delete property",
        ),
        ("'use strict'; (1).a = 2;", "TypeError: not an object"),
        (
            "'use strict'; const p = new Proxy({}, { set() { return false; } }); p.a = 1;",
            "TypeError: proxy: cannot set property",
        ),
        ("'a' in null", "TypeError: invalid 'in' operand"),
        (
            "({}) instanceof 1",
            "TypeError: invalid 'instanceof' right operand",
        ),
        (
            "({}) instanceof {}",
            "TypeError: invalid 'instanceof' right operand",
        ),
        (
            "class C extends 1 {}",
            "TypeError: parent class must be constructor",
        ),
        (
            "class C { #x = 1; static get(o) { return o.#x; } } C.get({});",
            "TypeError: private class field '#x' does not exist",
        ),
    ] {
        assert_eq!(eval_error(source), expected, "{source}");
    }
}

#[test]
fn json_parse_errors_report_reason_and_position() {
    for (source, expected) in [
        (
            "JSON.parse('')",
            "SyntaxError: Unexpected end of JSON input",
        ),
        (
            "JSON.parse('\"abc')",
            "SyntaxError: Unexpected end of JSON input",
        ),
        (
            "JSON.parse('{bad')",
            "SyntaxError: Expected property name or '}' in JSON at position 1 (line 1 column 2)",
        ),
        (
            "JSON.parse('{\"a\": 1,}')",
            "SyntaxError: Expected property name or '}' in JSON at position 8 (line 1 column 9)",
        ),
        (
            "JSON.parse('{\"a\" 1}')",
            "SyntaxError: Expected ':' after property name in JSON at position 5 (line 1 column 6)",
        ),
        (
            "JSON.parse('{\"a\": 1 \"b\": 2}')",
            "SyntaxError: Expected ',' or '}' after property value in JSON at position 8 (line 1 column 9)",
        ),
        (
            "JSON.parse('[1, 2 3]')",
            "SyntaxError: Expected ',' or ']' after array element in JSON at position 6 (line 1 column 7)",
        ),
        (
            "JSON.parse('[1, 2')",
            "SyntaxError: Expected ',' or ']' after array element in JSON at position 5 (line 1 column 6)",
        ),
        ("JSON.parse('[1,]')", "SyntaxError: unexpected token: ']'"),
        (
            "JSON.parse('{\"a\":}')",
            "SyntaxError: unexpected token: '}'",
        ),
        (
            "JSON.parse('1 2')",
            "SyntaxError: unexpected data at the end",
        ),
        (
            "JSON.parse(undefined)",
            "SyntaxError: unexpected token: 'undefined'",
        ),
        (
            r#"JSON.parse('"\\x"')"#,
            "SyntaxError: Bad escaped character in JSON at position 2 (line 1 column 3)",
        ),
        (
            r#"JSON.parse('"\\u123g"')"#,
            "SyntaxError: Bad Unicode escape in JSON at position 6 (line 1 column 7)",
        ),
        (
            r#"JSON.parse('"\\u12"')"#,
            "SyntaxError: Bad Unicode escape in JSON at position 5 (line 1 column 6)",
        ),
        (
            r#"JSON.parse('"a\nb"')"#,
            "SyntaxError: Bad control character in string literal in JSON at position 2 (line 1 column 3)",
        ),
        (
            "JSON.parse('01')",
            "SyntaxError: Unexpected number in JSON at position 0 (line 1 column 1)",
        ),
        (
            "JSON.parse('-')",
            "SyntaxError: No number after minus sign in JSON at position 0 (line 1 column 1)",
        ),
        (
            "JSON.parse('1.')",
            "SyntaxError: Unterminated fractional number in JSON at position 2 (line 1 column 3)",
        ),
        (
            "JSON.parse('1e+')",
            "SyntaxError: Exponent part is missing a number in JSON at position 3 (line 1 column 4)",
        ),
        (
            "JSON.parse('{\\n  \"a\": 1,\\n  \"b\": bad\\n}')",
            "SyntaxError: unexpected token: 'bad'",
        ),
        (
            "JSON.parse('{\\n  \"a\": 1,\\n  bad: 2\\n}')",
            "SyntaxError: Expected property name or '}' in JSON at position 14 (line 3 column 3)",
        ),
        (
            "JSON.rawJSON('{bad}')",
            "SyntaxError: invalid rawJSON string",
        ),
    ] {
        assert_eq!(eval_error(source), expected, "{source}");
    }
}

#[test]
fn syntax_and_validation_errors_name_the_offending_token_or_binding() {
    for (source, expected) in [
        (
            "1 + * 2",
            "SyntaxError: unexpected token in expression: '*'",
        ),
        ("(1 + 2", "SyntaxError: Unexpected end of input"),
        ("[1, ;]", "SyntaxError: unexpected token in expression: ';'"),
        (
            "({ a: })",
            "SyntaxError: unexpected token in expression: '}'",
        ),
        ("function () {}", "SyntaxError: function name expected"),
        ("class {}", "SyntaxError: class statement requires a name"),
        ("return 1;", "SyntaxError: return not in a function"),
        ("break;", "SyntaxError: break must be inside loop or switch"),
        ("continue;", "SyntaxError: continue must be inside loop"),
        ("const x;", "SyntaxError: missing initializer for variable"),
        ("let x = 1; let x = 2;", "SyntaxError: redeclaration of 'x'"),
        ("1 = 2", "SyntaxError: invalid assignment left-hand side"),
        (
            "'use strict'; function f(a, a) {}",
            "SyntaxError: duplicate parameter 'a'",
        ),
        ("const x: number = 1;", "SyntaxError: Unexpected token ':'"),
        (
            "function f(x: number) {}",
            "SyntaxError: Unexpected token ':'",
        ),
        (
            "interface Foo { a: number }",
            "SyntaxError: Unexpected identifier 'Foo'",
        ),
        (
            "const x = a as number;",
            "SyntaxError: Unexpected identifier 'as'",
        ),
        ("await 1;", "SyntaxError: Unexpected number"),
        (
            "function f() { await 1; }",
            "SyntaxError: Unexpected number",
        ),
        (
            "function f() { const x = await Promise.resolve(1); }",
            "SyntaxError: Unexpected identifier 'Promise'",
        ),
        ("const x = @;", "SyntaxError: unexpected token: '@'"),
    ] {
        assert_eq!(eval_error(source), expected, "{source}");
    }
}

/// An overflow the script doesn't catch reaches the host as the limit, and
/// one it catches is the RangeError a script expects.
#[test]
fn a_stack_overflow_is_a_limit_unless_the_script_catches_it() {
    let mut engine = Engine::new().expect("engine");
    let error = engine.run("function f() {\n  f();\n}\nf();");
    let Err(EngineError::StackOverflow { frames }) = error else {
        panic!("{error:?}");
    };
    // Error.stackTraceLimit keeps ten frames, innermost first.
    assert_eq!(frames.len(), 10);
    assert_eq!((frames[0].function.as_str(), frames[0].line), ("f", 2));
    // The engine, not the script, decides how many frames the limit keeps,
    // while an error keeps what Error.stackTraceLimit says.
    let error = engine.run("Error.stackTraceLimit = 0; function h() { h(); } h();");
    assert!(
        matches!(error, Err(EngineError::StackOverflow { ref frames }) if frames.len() == 10),
        "{error:?}"
    );
    // A script that catches the overflow still sees the stack it asked for,
    // with no frames.
    let stack = engine.eval_to_string(
        "function k() { k(); } try { k(); } catch (e) { e.stack.includes(' at ') }",
    );
    assert_eq!(stack, Ok("false".into()));
    let error = engine.run("throw new Error('x')");
    assert!(
        matches!(error, Err(EngineError::Thrown(ref exception)) if exception.frames.is_empty()),
        "{error:?}"
    );
    // A thrown value that isn't an error still names where it was thrown.
    let error = engine.run("Error.stackTraceLimit = 10;\nthrow 1;");
    assert!(
        matches!(error, Err(EngineError::Thrown(ref exception)) if exception.frames.first().is_some_and(|frame| frame.line == 2)),
        "{error:?}"
    );
    assert_eq!(
        engine.eval_to_string("function g() { g(); } try { g(); } catch (e) { String(e) }"),
        Ok("RangeError: Maximum call stack size exceeded".into())
    );
    assert_eq!(
        eval_error("throw new RangeError('Maximum call stack size exceeded')"),
        "RangeError: Maximum call stack size exceeded"
    );
}

/// Messages quote at most 64 code units of a key or a symbol's description,
/// and end a longer one in "...", so a long key costs a message nothing.
#[test]
fn messages_quote_the_start_of_a_long_key() {
    let exact = "k".repeat(64);
    let long = "k".repeat(65);
    let cut = format!("{exact}...");
    for (source, expected) in [
        (
            format!("null['{exact}']"),
            format!("TypeError: cannot read property '{exact}' of null"),
        ),
        (
            format!("null['{long}']"),
            format!("TypeError: cannot read property '{cut}' of null"),
        ),
        (
            format!("undefined['{long}'] = 1"),
            format!("TypeError: cannot set property '{cut}' of undefined"),
        ),
        (
            format!("null[Symbol('{long}')]"),
            format!("TypeError: cannot read property '{cut}' of null"),
        ),
        (
            format!("'use strict'; var o = Object.freeze({{ '{long}': 1 }}); o['{long}'] = 2"),
            format!("TypeError: '{cut}' is read-only"),
        ),
        (
            "var key = 'k'.repeat(1 << 24); null[key]".to_owned(),
            format!(
                "TypeError: cannot read property '{}...' of null",
                "k".repeat(64)
            ),
        ),
    ] {
        assert_eq!(eval_error(&source), expected, "{source}");
    }
}
