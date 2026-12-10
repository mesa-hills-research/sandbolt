// Fuzzilli profile for Sandbolt, an embeddable JavaScript engine in safe Rust.
// The target is `sandbolt-reprl` from Sandbolt's crates/sandbolt-fuzz, and
// setup.sh beside this file copies it into Sources/Fuzzilli/Profiles.

import Foundation

// The shim reads its limits from SANDBOLT_REPRL_* variables. REPRL starts it
// with the profile's environment only, so the profile passes on those it finds
// in Fuzzilli's own.
private let sandboltEnvironment = ProcessInfo.processInfo.environment.filter {
    $0.key.hasPrefix("SANDBOLT_REPRL_")
}

private func sandboltMilliseconds(_ name: String, _ fallback: UInt32) -> UInt32 {
    return sandboltEnvironment[name].flatMap { UInt32($0) } ?? fallback
}

// The shim stops a script at its deadline, and aborts a run that hasn't
// returned by deadline + grace + margin. Fuzzilli waits 1.5 s longer, so
// every slow run reaches the shim's oracles first.
private let sandboltTimeout =
    sandboltMilliseconds("SANDBOLT_REPRL_DEADLINE_MS", 500)
    + sandboltMilliseconds("SANDBOLT_REPRL_GRACE_MS", 2000)
    + sandboltMilliseconds("SANDBOLT_REPRL_MARGIN_MS", 1000) + 1500

extension ILType {
    static let sandboltShadowRealm = ILType.object(
        ofGroup: "ShadowRealm", withProperties: [], withMethods: ["evaluate", "importValue"])

    static let sandboltShadowRealmConstructor =
        ILType.constructor([] => .sandboltShadowRealm)
        + .object(ofGroup: "ShadowRealmConstructor", withProperties: ["prototype"], withMethods: [])
}

private let sandboltShadowRealms = ObjectGroup(
    name: "ShadowRealm",
    instanceType: .sandboltShadowRealm,
    properties: [:],
    methods: [
        "evaluate": [.string] => .jsAnything,
        "importValue": [.string, .string] => .jsPromise(),
    ]
)

private let sandboltShadowRealmConstructor = ObjectGroup(
    name: "ShadowRealmConstructor",
    instanceType: .sandboltShadowRealmConstructor,
    properties: [
        "prototype": .object()
    ],
    methods: [:]
)

// Code for a ShadowRealm, which sees none of the outer program's variables.
private let sandboltShadowRealmCodeGenerator = CodeGenerator(
    "SandboltShadowRealmCodeGenerator",
    [
        GeneratorStub("SandboltShadowRealmCodeBeginGenerator", provides: [.javascript]) { b in
            b.emit(BeginRealmCodeString())
            b.buildPrefix()
        },
        GeneratorStub(
            "SandboltShadowRealmCodeEndGenerator", inContext: .single([.javascript]),
            produces: [.realmCodeString]
        ) { b in
            b.emit(EndRealmCodeString())
        },
    ])

private let sandboltShadowRealmEvaluateGenerator = CodeGenerator(
    "SandboltShadowRealmEvaluateGenerator", inputs: .required(.realmCodeString)
) { b, code in
    let realm =
        b.randomVariable(ofType: .sandboltShadowRealm)
        ?? b.construct(b.createNamedVariable(forBuiltin: "ShadowRealm"))
    // An object as the completion value throws a TypeError, as does
    // evaluating code that declares a name twice.
    b.callMethod("evaluate", on: realm, withArgs: [code], guard: probability(0.9))
}

let sandboltProfile = Profile(
    processArgs: { _ in
        ["--reprl"]
    },

    processArgsReference: nil,

    processEnv: sandboltEnvironment,

    maxExecsBeforeRespawn: 1000,

    timeout: Timeout.value(sandboltTimeout),

    codePrefix: """
        """,

    codeSuffix: """
        """,

    ecmaVersion: ECMAScriptVersion.es6,

    startupTests: [
        // Check that the fuzzilli integration is available.
        ("fuzzilli('FUZZILLI_PRINT', 'test')", .shouldSucceed),

        // A panic, an abort and a native stack overflow.
        ("fuzzilli('FUZZILLI_CRASH', 0)", .shouldCrash),
        ("fuzzilli('FUZZILLI_CRASH', 1)", .shouldCrash),
        ("fuzzilli('FUZZILLI_CRASH', 2)", .shouldCrash),
        // Host work that returns after the grace, that never returns, and that
        // holds more memory than the limit.
        ("fuzzilli('FUZZILLI_CRASH', 3)", .shouldCrash),
        ("fuzzilli('FUZZILLI_CRASH', 4)", .shouldCrash),
        ("fuzzilli('FUZZILLI_CRASH', 5)", .shouldCrash),

        // The deadline, the stack budget and the heap cap end a script cleanly.
        ("for (;;) {}", .shouldNotCrash),
        ("function f() { f(); } f();", .shouldNotCrash),
        ("new ArrayBuffer(1024 * 1024 * 1024);", .shouldNotCrash),
    ],

    additionalCodeGenerators: [
        (sandboltShadowRealmCodeGenerator, 1),
        (sandboltShadowRealmEvaluateGenerator, 5),
    ],

    additionalProgramTemplates: WeightedList<ProgramTemplate>([]),

    disabledCodeGenerators: [],

    disabledMutators: [],

    additionalBuiltins: [
        "print": .function([.jsAnything] => .undefined),
        "ShadowRealm": .sandboltShadowRealmConstructor,
    ],

    additionalObjectGroups: [sandboltShadowRealms, sandboltShadowRealmConstructor],

    additionalEnumerations: [],

    additionalOptionsBags: [],

    optionalPostProcessor: nil
)
