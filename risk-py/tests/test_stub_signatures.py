"""The type stub must describe the compiled module: names, parameters, defaults, and kinds."""

import ast
import inspect
from pathlib import Path
from typing import Any, Union

import risk_rs as risk
from risk_rs import _risk_rs as native

FunctionNode = Union[ast.FunctionDef, ast.AsyncFunctionDef]
Parameter = tuple[str, str, object]

NO_DEFAULT = "<required>"
# PyO3 writes `...` for a default that is not a Python literal, such as an enum member.
OPAQUE_DEFAULT = "..."
STUB = Path(risk.__file__).with_name("_risk_rs.pyi")
# Slots that PyO3 implements as ordinary methods, so their parameters are visible.
CHECKED_DUNDERS = {"__init__", "__enter__", "__exit__", "__copy__", "__deepcopy__"}


def is_checked(name: str) -> bool:
    return not name.startswith("_") or name in CHECKED_DUNDERS


def decorators(node: FunctionNode) -> set[str]:
    return {ast.unparse(d) for d in node.decorator_list}


def stub_default(node: ast.expr | None) -> object:
    if node is None:
        return NO_DEFAULT
    return eval(ast.unparse(node), dict(vars(native)))  # the stub is a file of this package


def stub_parameters(node: FunctionNode) -> list[Parameter]:
    args = node.args
    positional = [(a.arg, "positional_only") for a in args.posonlyargs]
    positional += [(a.arg, "positional_or_keyword") for a in args.args]
    missing = len(positional) - len(args.defaults)
    defaults: list[ast.expr | None] = [*([None] * missing), *args.defaults]
    out: list[Parameter] = [
        (name, kind, stub_default(default))
        for (name, kind), default in zip(positional, defaults)
    ]
    if args.vararg:
        out.append((args.vararg.arg, "var_positional", NO_DEFAULT))
    for arg, default in zip(args.kwonlyargs, args.kw_defaults):
        out.append((arg.arg, "keyword_only", stub_default(default)))
    if args.kwarg:
        out.append((args.kwarg.arg, "var_keyword", NO_DEFAULT))
    return out


def runtime_parameters(obj: Any) -> list[Parameter]:
    return [
        (
            p.name,
            p.kind.name.lower(),
            NO_DEFAULT
            if p.default is p.empty
            else OPAQUE_DEFAULT
            if p.default is Ellipsis
            else p.default,
        )
        for p in inspect.signature(obj).parameters.values()
    ]


def same_default(stub: object, runtime: object) -> bool:
    if NO_DEFAULT in (stub, runtime):
        return stub == runtime
    if runtime == OPAQUE_DEFAULT:
        return True
    return type(stub) is type(runtime) and stub == runtime


def compare_parameters(where: str, stub: list[Parameter], runtime: list[Parameter]) -> list[str]:
    if [p[:2] for p in stub] == [p[:2] for p in runtime] and all(
        same_default(s[2], r[2]) for s, r in zip(stub, runtime)
    ):
        return []
    return [f"{where}: stub {stub} != runtime {runtime}"]


def compare_names(where: str, stub: set[str], runtime: set[str]) -> list[str]:
    return [f"{where}.{n}: only in the stub" for n in sorted(stub - runtime)] + [
        f"{where}.{n}: missing from the stub" for n in sorted(runtime - stub)
    ]


def compare_constructor(cls: type, node: FunctionNode | None) -> list[str]:
    where = f"{cls.__name__}.__init__"
    try:
        runtime = runtime_parameters(cls)
    except ValueError:  # PyO3 gives no signature to a class without a constructor
        if node is None or (node.returns and ast.unparse(node.returns) == "NoReturn"):
            return []
        return [f"{where}: declared in the stub, but the class has no constructor"]
    if node is None:
        return [f"{where}: missing from the stub, runtime {runtime}"] if runtime else []
    return compare_parameters(where, stub_parameters(node)[1:], runtime)


def compare_class(cls: type, node: ast.ClassDef) -> list[str]:
    methods = {
        m.name: m
        for m in node.body
        if isinstance(m, (ast.FunctionDef, ast.AsyncFunctionDef)) and is_checked(m.name)
    }
    attributes = {
        t.id
        for item in node.body
        for t in (
            [item.target]
            if isinstance(item, ast.AnnAssign)
            else item.targets
            if isinstance(item, ast.Assign)
            else []
        )
        if isinstance(t, ast.Name)
    }
    constructor = methods.pop("__init__", None)
    runtime = {n: v for n, v in vars(cls).items() if is_checked(n) and n != "__init__"}
    problems = compare_names(cls.__name__, set(methods) | attributes, set(runtime))
    problems += compare_constructor(cls, constructor)
    for name, method in methods.items():
        if name not in runtime:
            continue
        where, member = f"{cls.__name__}.{name}", runtime[name]
        marks = decorators(method)
        if "property" in marks or not callable(getattr(cls, name)):
            if "property" not in marks or callable(getattr(cls, name)):
                problems.append(f"{where}: property on one side and method on the other")
            continue
        static = isinstance(member, staticmethod)
        if static != ("staticmethod" in marks):
            problems.append(f"{where}: staticmethod on one side only")
            continue
        skip = 0 if static else 1  # self
        problems += compare_parameters(
            where,
            stub_parameters(method)[skip:],
            runtime_parameters(getattr(cls, name))[skip:],
        )
    for name in attributes & set(runtime):
        if callable(getattr(cls, name)) and not isinstance(getattr(cls, name), cls):
            problems.append(f"{cls.__name__}.{name}: attribute in the stub, method at runtime")
    return problems


def find_mismatches() -> tuple[list[str], int]:
    """Returns the mismatches and the number of classes and functions compared."""
    body = ast.parse(STUB.read_text(encoding="utf-8")).body
    classes = {n.name: n for n in body if isinstance(n, ast.ClassDef) and is_checked(n.name)}
    functions = {n.name: n for n in body if isinstance(n, ast.FunctionDef) and is_checked(n.name)}
    if not risk.HAS_MARGIN_ORACLE:
        classes.pop("MarginRsOracle")
    public = {n: v for n, v in vars(native).items() if is_checked(n) and callable(v)}
    problems = compare_names("risk_rs", set(classes) | set(functions), set(public))
    for name, node in classes.items():
        # Exceptions declare nothing of their own.
        if name in public and not issubclass(public[name], BaseException):
            problems += compare_class(public[name], node)
    for name, function in functions.items():
        if name in public:
            problems += compare_parameters(
                name, stub_parameters(function), runtime_parameters(public[name])
            )
    return problems, len(classes) + len(functions)


def test_stub_matches_runtime_signatures() -> None:
    problems, compared = find_mismatches()
    assert compared > 50
    assert not problems, "\n" + "\n".join(problems)


def test_package_exports_every_native_name() -> None:
    native_names = {n for n, v in vars(native).items() if not n.startswith("_") and callable(v)}
    assert native_names <= set(risk.__all__)


def test_comparison_detects_each_kind_of_difference() -> None:
    def parse(signature: str) -> list[Parameter]:
        node = ast.parse(f"def f({signature}): ...").body[0]
        assert isinstance(node, ast.FunctionDef)
        return stub_parameters(node)

    base = parse("a, b=1, *, c=None")
    assert compare_parameters("f", base, list(base)) == []
    for other in ("_a, b=1, *, c=None", "a, b=2, *, c=None", "a, b, *, c=None", "a, b=1, c=None"):
        assert compare_parameters("f", parse(other), base) != [], other
    opaque: list[Parameter] = [("a", "positional_or_keyword", OPAQUE_DEFAULT)]
    assert compare_parameters("f", parse("a=1"), opaque) == []
    assert compare_parameters("f", parse("a"), opaque) != []


def test_zero_fee_model_accepts_the_instrument_id_keyword() -> None:
    zero = risk.ZeroFeeModel()
    assert zero.sell_fee_bound(1) == risk.SellFeeBound.NonIncreasing
    assert zero.sell_fee_bound(instrument_id=1) == risk.SellFeeBound.NonIncreasing
