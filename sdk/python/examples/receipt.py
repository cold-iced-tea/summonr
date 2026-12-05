from summonr import Ritual, Str, Int, List, Object

r = Ritual("receipt-total",
    description=("Read a pasted receipt, extract the line amounts and any discounts with a model, "
                 "add them up in code, and check the result against the printed subtotal."),
    essence={"requests": 1, "tokens": 8000, "tool_calls": 5, "time": "2m"},
    model="ollama/qwen3:4b", settings={"temperature": 0},
    reagents={"data": ["sum_integers", "arithmetic", "count", "assert"]})
text = r.input("text", Str)
extracted = r.model(id="extract", prompt=text,
    instructions="""You read receipts. Copy amounts; never calculate. Write every amount in cents, as an integer
(4.50 is 450, 2,221.99 is 222199).
- line_items_cents: one amount for each purchased line, in order. The amount is the rightmost
  number on that line. A line such as "3 x Bagel 9.00" is one line: copy 900, never the unit
  price, and never repeat the line.
- discounts_cents: every discount, coupon or saving printed above the subtotal, as a positive
  number. Empty if there are none.
- printed_subtotal_cents: the subtotal printed on the receipt.
Leave out the subtotal, tax, tips, totals and payments. Answer with JSON only.
""",
    returns=Object({
        "line_items_cents": List[Int(min=0, max=10000000)](max_items=200),
        "discounts_cents": List[Int(min=0, max=10000000)](max_items=20),
        "printed_subtotal_cents": Int(min=0),
    }))
lines = r.data.count(extracted.line_items_cents, id="lines")
items = r.data.sum_integers(extracted.line_items_cents, id="items")
discounts = r.data.sum_integers(extracted.discounts_cents, id="discounts")
total = r.data.arithmetic(items, discounts, "subtract", id="total")
r.fail_if(total != extracted.printed_subtotal_cents,
          "the line items do not add up to the printed subtotal; check the receipt by hand",
          id="mismatch")
r.returns({"line_items_cents": extracted.line_items_cents,
           "discounts_cents": extracted.discounts_cents,
           "lines": lines, "subtotal_cents": total},
          schema=Object({"line_items_cents": List[Int], "discounts_cents": List[Int],
                         "lines": Int(min=0), "subtotal_cents": Int(min=0)}))

if __name__ == "__main__":
    r.emit()
