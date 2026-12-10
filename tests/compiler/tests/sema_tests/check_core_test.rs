// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use kyanos_diag::{FileId, Severity};
use kyanos_parse::parse;
use kyanos_sema::{analyze, SemaErrorCode, SemaOutput, SymbolKind, Ty};

/// Parses `src` and executes semantic analysis on the resulting AST.
fn run_sema(src: &str) -> SemaOutput {
    let parsed = parse(src);
    assert!(
        !parsed.has_errors(),
        "unexpected parse errors in test input:\n{:?}",
        parsed.errors
    );
    analyze(&parsed.program, FileId::new(0))
}

/// Returns `true` if `out` recorded at least one error diagnostic with `code`.
fn has_error_code(out: &SemaOutput, code: SemaErrorCode) -> bool {
    out.diagnostics()
        .iter()
        .any(|d| d.severity == Severity::Error && d.code == Some(code.as_str()))
}

/// Asserts that every recorded node type in the entry module is concrete and non-error.
fn assert_no_unresolved_or_error_nodes(out: &SemaOutput) {
    let entry = out.model.entry_module().expect("entry module must exist");
    for (idx, ty_opt) in entry.node_types().iter().enumerate() {
        if let Some(ty) = ty_opt {
            assert!(
                !out.model.types.is_unresolved(*ty),
                "NodeId({}) remained unresolved: {:?}",
                idx,
                out.model.types.get(*ty)
            );
            assert!(
                !out.model.types.is_error(*ty),
                "NodeId({}) ended up as Ty::Error",
                idx
            );
        }
    }
}

/// Verifies arithmetic, string concatenation, shift, increment/decrement, and assignment typing rules.
#[test]
fn test_operators_arithmetic_strings_shifts_and_assignments() {
    let ok_src = r#"
function ok(a: int, b: int, s1: string, s2: string, big: ulong, sh: byte): int {
    let s = s1 + s2;
    let rem_i = a % b;
    let rem_f = 5.5 % 2.0;
    let pow_i = a ** 2;
    let pow_f = 2.0 ** 3.0;
    let shifted = big << sh;
    let mut_i = a;
    mut_i++;
    --mut_i;
    let mut_f = 1.5;
    mut_f++;
    let chained = mut_i = b;
    return chained + rem_i + pow_i;
}
"#;
    let ok_out = run_sema(ok_src);
    assert!(
        !ok_out.has_errors(),
        "unexpected diagnostics: {:?}",
        ok_out.diagnostics()
    );
    assert_no_unresolved_or_error_nodes(&ok_out);

    let bad_src = r#"
function bad(i: int, d: double, u: uint, s: string): void {
    let x = i + d;
    let y = s + i;
    let z = -u;
}
"#;
    let bad_out = run_sema(bad_src);
    assert!(has_error_code(&bad_out, SemaErrorCode::TypeMismatch));
    assert!(has_error_code(
        &bad_out,
        SemaErrorCode::InvalidCastOrOperator
    ));
}

/// Verifies the explicit `as` cast permission matrix and `==`/`!=` comparison rules including `null`.
#[test]
fn test_explicit_cast_matrix_and_equality() {
    let ok_src = r#"
enum Status { Ok = 200, NotFound = 404 }
class Base {}
class Derived extends Base {}

function ok(
    i: int,
    c: char,
    b: bool,
    st: Status,
    base: Base,
    der: Derived,
    opt: int?,
    ptr: *int,
    sz: size_t
): bool {
    let d: double = i as double;
    let ci: int = c as int;
    let ic: char = i as char;
    let bi: int = b as int;
    let si: int = st as int;
    let ist: Status = i as Status;
    let up: Base = der as Base;
    let down: Derived = base as Derived;
    let boxed: Object = i as Object;
    let unboxed: int = boxed as int;
    let raw: rawptr = ptr as rawptr;
    let p2: *const int = raw as *const int;
    let p_sz: size_t = raw as size_t;
    let sz_p: rawptr = sz as rawptr;

    let eq1 = opt == null;
    let eq2 = null != ptr;
    let eq3 = base == der;
    return eq1 && eq2 && eq3;
}
"#;
    let ok_out = run_sema(ok_src);
    assert!(
        !ok_out.has_errors(),
        "unexpected diagnostics: {:?}",
        ok_out.diagnostics()
    );
    assert_no_unresolved_or_error_nodes(&ok_out);

    let bad_src = r#"
class User {}
function bad(i: int, s: string, u: User): void {
    let b: bool = i as bool;
    let n: int = s as int;
    let r: rawptr = u as rawptr;
    let cmp = i == s;
}
"#;
    let bad_out = run_sema(bad_src);
    let cast_errs = bad_out
        .diagnostics()
        .iter()
        .filter(|d| d.code == Some(SemaErrorCode::InvalidCastOrOperator.as_str()))
        .count();
    assert_eq!(cast_errs, 3, "diagnostics: {:?}", bad_out.diagnostics());
    assert!(has_error_code(&bad_out, SemaErrorCode::TypeMismatch));
}

/// Verifies `struct` literal initialization (defaults, shorthand, spread) and `new Struct(...)` constraints.
#[test]
fn test_struct_instantiation_defaults_spread_and_new() {
    let ok_src = r#"
struct Config {
    host: string = "localhost";
    port: int;
}

struct Vec2 {
    x: double;
    y: double;
    constructor(x: double, y: double) {
        this.x = x;
        this.y = y;
    }
}

function test(): void {
    let x = 1.0;
    let y = 2.0;
    let v1 = Vec2 { x, y };
    let v2 = new Vec2(3.0, 4.0);
    let c1 = Config { port: 8080 };
    let c2 = Config { ...c1, port: 9090 };
}
"#;
    let ok_out = run_sema(ok_src);
    assert!(
        !ok_out.has_errors(),
        "unexpected diagnostics: {:?}",
        ok_out.diagnostics()
    );
    assert_no_unresolved_or_error_nodes(&ok_out);

    let bad_src = r#"
struct Plain {
    x: int;
    y: int;
}

function bad(): void {
    let p1 = Plain { x: 1 };
    let p2 = Plain { x: 1, x: 2, y: 3 };
    let p3 = Plain { x: 1, y: 2, z: 3 };
    let p4 = new Plain();
}
"#;
    let bad_out = run_sema(bad_src);
    assert!(has_error_code(&bad_out, SemaErrorCode::TypeMismatch));
    assert!(has_error_code(&bad_out, SemaErrorCode::DuplicateMember));
    assert!(has_error_code(&bad_out, SemaErrorCode::UndefinedMember));
    assert!(has_error_code(
        &bad_out,
        SemaErrorCode::InvalidCastOrOperator
    ));
}

/// Verifies `class` constructor inheritance, `get`/`set` accessors, `readonly`, and `const` value-type immutability.
#[test]
fn test_class_constructors_accessors_readonly_and_const_mutability() {
    let ok_src = r#"
class Base {
    readonly id: int;
    constructor(id: int) {
        this.id = id;
    }
    greet(): string {
        return "hi";
    }
}

class Derived extends Base {
    #secret: int = 0;
    constructor(id: int, secret: int) {
        super(id);
        this.#secret = secret;
    }
    get secret() {
        return this.#secret;
    }
    set secret(v: int) {
        this.#secret = v;
    }
    overrideGreet(): string {
        return super.greet();
    }
}

class InheritedCtor extends Base {}
class DefaultCtor {}

struct Point {
    x: int;
    y: int;
}

function ok(): void {
    let d = new Derived(1, 42);
    let s: int = d.secret;
    d.secret = 100;
    let inh = new InheritedCtor(2);
    let def = new DefaultCtor();

    let p = Point { x: 1, y: 2 };
    p.x = 10;
}
"#;
    let ok_out = run_sema(ok_src);
    assert!(
        !ok_out.has_errors(),
        "unexpected diagnostics: {:?}",
        ok_out.diagnostics()
    );
    assert_no_unresolved_or_error_nodes(&ok_out);

    let bad_src = r#"
class Account {
    readonly id: int;
    #bal: int = 0;
    constructor(id: int) { this.id = id; }
    get balance(): int { return this.#bal; }
    static helper(): void {
        let selfRef = this;
    }
}

struct Point { x: int; y: int; }

function bad(): void {
    const c = 10;
    c = 20;

    const pt = Point { x: 1, y: 2 };
    pt.x = 3;

    const acc = new Account(1);
    acc.id = 2;
    acc.balance = 50;
    super.helper();
}
"#;
    let bad_out = run_sema(bad_src);
    let imm_count = bad_out
        .diagnostics()
        .iter()
        .filter(|d| d.code == Some(SemaErrorCode::ImmutableMutation.as_str()))
        .count();
    assert_eq!(imm_count, 4, "diagnostics: {:?}", bad_out.diagnostics());
    assert!(has_error_code(&bad_out, SemaErrorCode::InvalidSelfOrSuper));
}

/// Verifies optional/default arguments, rest parameters (`...args`), arity mismatches, and template string interpolation.
#[test]
fn test_calls_rest_params_and_template_strings() {
    let ok_src = r#"
struct Vec2 { x: double; y: double; }

function addOpt(a: int, b: int = 10): int {
    return a + b;
}

function ok(): string {
    let v = Vec2 { x: 1.0, y: 2.0 };
    let r1 = addOpt(5);
    let r2 = addOpt(5, 20);
    console.log("values", r1, r2, true);
    return `r1=${r1}, v=${v}`;
}
"#;
    let ok_out = run_sema(ok_src);
    assert!(
        !ok_out.has_errors(),
        "unexpected diagnostics: {:?}",
        ok_out.diagnostics()
    );
    assert_no_unresolved_or_error_nodes(&ok_out);

    let bad_src = r#"
function noop(): void {}
function takeTwo(a: int, b: int): void {}

function bad(): void {
    takeTwo(1);
    takeTwo(1, 2, 3);
    let s = `bad: ${noop()}`;
}
"#;
    let bad_out = run_sema(bad_src);
    let arg_errs = bad_out
        .diagnostics()
        .iter()
        .filter(|d| d.code == Some(SemaErrorCode::ArgumentCountMismatch.as_str()))
        .count();
    assert_eq!(arg_errs, 2, "diagnostics: {:?}", bad_out.diagnostics());
    assert!(has_error_code(
        &bad_out,
        SemaErrorCode::InvalidCastOrOperator
    ));
}

/// Verifies block scoping, labeled `break`/`continue`, non-recursive return inference, and recursion cycle errors.
#[test]
fn test_statements_control_flow_and_return_inference() {
    let ok_src = r#"
function caller() {
    return callee();
}

function callee() {
    return 42;
}

function voidFn() {
    let x = 1;
    {
        let x = "shadowed";
        console.log(x);
    }
    outer: for (let i = 0; i < 10; i += 1) {
        if (i == 5) {
            continue outer;
        }
        if (i == 8) {
            break outer;
        }
    }
    done: {
        break done;
    }
}
"#;
    let ok_out = run_sema(ok_src);
    assert!(
        !ok_out.has_errors(),
        "unexpected diagnostics: {:?}",
        ok_out.diagnostics()
    );
    assert_no_unresolved_or_error_nodes(&ok_out);

    let entry = ok_out.model.entry_module().unwrap();
    let caller_sym = ok_out
        .model
        .symbols
        .lookup(entry.root_scope, "caller")
        .unwrap();
    match ok_out
        .model
        .types
        .get(ok_out.model.symbols.get(caller_sym).ty.unwrap())
    {
        Ty::Function(f) => assert_eq!(f.ret, ok_out.model.types.f64()),
        other => panic!("expected Function, got {:?}", other),
    }

    let bad_src = r#"
function collide(a: int): void {
    let a = 10;
}

function selfRec(n: int) {
    if (n <= 1) { return 1; }
    return n * selfRec(n - 1);
}

function mutA(n: int) { return mutB(n); }
function mutB(n: int) { return mutA(n); }

function badFlow(n: int): void {
    if (n) {}
    break;
    continue;
    blk: {
        continue blk;
    }
    break missingLabel;
}
"#;
    let bad_out = run_sema(bad_src);
    assert!(has_error_code(&bad_out, SemaErrorCode::DuplicateDefinition));
    assert!(has_error_code(
        &bad_out,
        SemaErrorCode::MissingTypeAnnotation
    ));
    assert!(has_error_code(&bad_out, SemaErrorCode::TypeMismatch));
    let flow_errs = bad_out
        .diagnostics()
        .iter()
        .filter(|d| d.code == Some(SemaErrorCode::InvalidControlFlowContext.as_str()))
        .count();
    assert_eq!(flow_errs, 4, "diagnostics: {:?}", bad_out.diagnostics());
}

/// Runs the Phase 3 MVP checkpoint covering Fibonacci, FizzBuzz, `sum(int[])`, `struct Vector2`, and `class Account`.
#[test]
fn test_mvp_checkpoint_fibonacci_fizzbuzz_struct_and_class() {
    let src = r#"
struct Vector2 {
    x: double;
    y: double;

    constructor(x: double, y: double) {
        this.x = x;
        this.y = y;
    }

    public lengthSq(): double {
        return this.x * this.x + this.y * this.y;
    }

    public add(dx: double, dy: double): void {
        this.x += dx;
        this.y += dy;
    }
}

class Account {
    readonly id: int;
    #balance: double = 0.0;

    constructor(id: int, initial: double) {
        this.id = id;
        this.#balance = initial;
    }

    public get balance(): double {
        return this.#balance;
    }

    public deposit(amount: double): void {
        this.#balance += amount;
    }
}

function fib(n: int): int {
    if (n <= 1) {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

function fizzBuzz(limit: int): void {
    for (let i = 1; i <= limit; i += 1) {
        if (i % 15 == 0) {
            console.log("FizzBuzz");
        } else if (i % 3 == 0) {
            console.log("Fizz");
        } else if (i % 5 == 0) {
            console.log("Buzz");
        } else {
            console.log(`${i}`);
        }
    }
}

function sum(arr: int[]): int {
    let total = 0;
    for (let i = 0; i < arr.length; i += 1) {
        total += arr[i];
    }
    return total;
}

function main(): int {
    let f = fib(10);
    fizzBuzz(15);
    let total = sum([1, 2, 3, 4, 5]);
    let v = new Vector2(3.0, 4.0);
    v.add(1.0, 2.0);
    let acc = new Account(1, v.lengthSq());
    acc.deposit(100.0);
    console.log(`fib=${f}, sum=${total}, bal=${acc.balance}`);
    return 0;
}
"#;
    let out = run_sema(src);
    assert!(
        !out.has_errors(),
        "MVP checkpoint failed with diagnostics:\n{:?}",
        out.diagnostics()
    );
    assert_no_unresolved_or_error_nodes(&out);

    let entry = out.model.entry_module().unwrap();
    let main_sym = out.model.symbols.lookup(entry.root_scope, "main").unwrap();
    match out
        .model
        .types
        .get(out.model.symbols.get(main_sym).ty.unwrap())
    {
        Ty::Function(f) => assert_eq!(f.ret, out.model.types.i32()),
        other => panic!("expected Function, got {:?}", other),
    }

    let acc_sym = out
        .model
        .symbols
        .lookup(entry.root_scope, "Account")
        .unwrap();
    let bal_field = out
        .model
        .symbols
        .lookup_member(acc_sym, "#balance")
        .unwrap();
    assert_eq!(
        out.model.symbols.get(bal_field).ty,
        Some(out.model.types.f64())
    );
    let _ = SymbolKind::Variable {
        binding: kyanos_sema::BindingKind::Let,
        is_global: false,
    };
}

/// Verifies integer literals cast directly to `char`, `rawptr`, or `*T` bind to `u32`/`usize` instead of `double`.
#[test]
fn test_cast_int_literal_to_char_and_pointer_binds_integer_type() {
    let ok_src = r#"
function test(): char {
    let c: char = 65 as char;
    let p: rawptr = 0 as rawptr;
    let q: *int = 4096 as *int;
    return c;
}
"#;
    let parsed = parse(ok_src);
    assert!(!parsed.has_errors());
    let out = analyze(&parsed.program, FileId::new(0));
    assert!(
        !out.has_errors(),
        "unexpected diagnostics: {:?}",
        out.diagnostics()
    );
    assert_no_unresolved_or_error_nodes(&out);

    // Ensure no node inside `test()` fell back to `f64`.
    let entry = out.model.entry_module().unwrap();
    for ty_opt in entry.node_types() {
        if let Some(ty) = ty_opt {
            assert_ne!(
                *ty,
                out.model.types.f64(),
                "integer literal in char/pointer cast must not default to f64"
            );
        }
    }

    // Verify `u32` (`65`) and `usize` (`0`, `4096`) are recorded as concrete inner literal types.
    let recorded_tys: Vec<_> = entry.node_types().iter().flatten().copied().collect();
    assert!(recorded_tys.contains(&out.model.types.u32()));
    assert!(recorded_tys.contains(&out.model.types.usize()));

    // Negative integer literal cast to `char` should fail range check against `u32`.
    let bad_src = r#"
function bad(): char {
    return (-1) as char;
}
"#;
    let bad_out = run_sema(bad_src);
    assert!(
        has_error_code(&bad_out, SemaErrorCode::IntegerLiteralOutOfRange),
        "expected IntegerLiteralOutOfRange, got: {:?}",
        bad_out.diagnostics()
    );
}
