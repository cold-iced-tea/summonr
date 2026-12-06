#!/usr/bin/env python3
"""Deterministic calculator for the TAT-QA benchmark, run by Summonr's cmd reagent.

argv[1]: --expr=EXPRESSION  (numbers, + - * /, parentheses, unary minus; nothing else)
stdin:   the context (table and paragraphs) the numbers must come from

Prints JSON: {"value": float, "rounded": float, "numbers": [...], "ungrounded": [...]}
A number is grounded when it appears in the context (ignoring $ , % and parentheses), or is one of the
constants 1, 2, 3, 4, 12, 100, 1000 (averages, percentages, scale changes). Exit 2 on a malformed expression.
"""
import ast, json, re, sys
from decimal import Decimal, ROUND_HALF_UP, getcontext

getcontext().prec = 40
CONSTANTS = {Decimal(c) for c in ("1", "2", "3", "4", "12", "100", "1000")}


def fail(msg):
    print(json.dumps({"error": msg}))
    sys.exit(2)


def context_numbers(text):
    out = set()
    for m in re.finditer(r"\d[\d,]*(?:\.\d+)?|\.\d+", text):
        try:
            out.add(Decimal(m.group(0).replace(",", "")))
        except Exception:
            pass
    return out


def evaluate(node, seen):
    if isinstance(node, ast.Expression):
        return evaluate(node.body, seen)
    if isinstance(node, ast.Constant) and isinstance(node.value, (int, float)) and not isinstance(node.value, bool):
        d = Decimal(str(node.value))
        seen.append(d)
        return d
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, (ast.USub, ast.UAdd)):
        v = evaluate(node.operand, seen)
        return -v if isinstance(node.op, ast.USub) else v
    if isinstance(node, ast.BinOp) and isinstance(node.op, (ast.Add, ast.Sub, ast.Mult, ast.Div)):
        a, b = evaluate(node.left, seen), evaluate(node.right, seen)
        if isinstance(node.op, ast.Add):
            return a + b
        if isinstance(node.op, ast.Sub):
            return a - b
        if isinstance(node.op, ast.Mult):
            return a * b
        if b == 0:
            fail("division by zero")
        return a / b
    fail(f"not allowed in an expression: {ast.dump(node)[:80]}")


def main():
    if len(sys.argv) != 2 or not sys.argv[1].startswith("--expr="):
        fail("usage: tatqa-calc.py --expr=EXPRESSION < context")
    # Formatting the report itself uses: thousands separators, currency and percent signs carry no arithmetic.
    expr = re.sub(r"[,$%]", "", sys.argv[1][len("--expr="):])
    if len(expr) > 500 or not re.fullmatch(r"[0-9.+\-*/() ]+", expr):
        fail("expression may contain only numbers, + - * / and parentheses")
    try:
        tree = ast.parse(expr, mode="eval")
    except SyntaxError as e:
        fail(f"malformed expression: {e.msg}")
    seen = []
    value = evaluate(tree, seen)
    known = context_numbers(sys.stdin.read())
    ungrounded = sorted({str(n) for n in seen if abs(n) not in known and abs(n) not in CONSTANTS})
    rounded = value.quantize(Decimal("0.01"), rounding=ROUND_HALF_UP)
    print(json.dumps({"value": float(value), "rounded": float(rounded),
                      "numbers": [str(n) for n in seen], "ungrounded": ungrounded}))


if __name__ == "__main__":
    main()
