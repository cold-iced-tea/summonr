# Read a receipt, add in code

Source: `examples/03-receipt-total/receipt-total.yaml`. One model step extracts integer cents; pure `data.sum_integers`, `data.arithmetic`, and `data.assert` verify the printed subtotal in code.

```yaml
language_version: 1
ritual: receipt-total
description: Read a pasted receipt, extract the line amounts and any discounts with a model, add them up in code, and check the result against the printed subtotal.
inputs:
  text: {type: string}
model: ollama/qwen3:4b
settings: {temperature: 0}
reagents:
  data: {select: [sum_integers, arithmetic, count, assert]}
mana: {requests: 1, tokens: 8000, tool_calls: 5, time: 2m}
steps:
  - id: extract
    model:
      instructions: |
        You read receipts. Copy amounts; never calculate. Write every amount in cents, as an integer
        (4.50 is 450, 2,221.99 is 222199).
        - line_items_cents: one amount for each purchased line, in order.
        - discounts_cents: every discount, coupon or saving printed above the subtotal, as a positive number.
        - printed_subtotal_cents: the subtotal printed on the receipt.
        Answer with JSON only.
      prompt: "${inputs.text}"
      schema:
        type: object
        required: [line_items_cents, discounts_cents, printed_subtotal_cents]
        additionalProperties: false
        properties:
          line_items_cents: {type: array, maxItems: 200, items: {type: integer, minimum: 0, maximum: 10000000}}
          discounts_cents: {type: array, maxItems: 20, items: {type: integer, minimum: 0, maximum: 10000000}}
          printed_subtotal_cents: {type: integer, minimum: 0}
  - id: lines
    operation: data.count
    arguments: {value: "${steps.extract.output.line_items_cents}"}
  - id: items
    operation: data.sum_integers
    arguments: {values: "${steps.extract.output.line_items_cents}"}
  - id: discounts
    operation: data.sum_integers
    arguments: {values: "${steps.extract.output.discounts_cents}"}
  - id: total
    operation: data.arithmetic
    arguments: {left: "${steps.items.output}", right: "${steps.discounts.output}", operator: subtract}
  - if: steps.total.output != steps.extract.output.printed_subtotal_cents
    then:
      - id: mismatch
        operation: data.assert
        arguments:
          condition: false
          message: "the line items do not add up to the printed subtotal; check the receipt by hand"
return:
  line_items_cents: "${steps.extract.output.line_items_cents}"
  discounts_cents: "${steps.extract.output.discounts_cents}"
  lines: "${steps.lines.output}"
  subtotal_cents: "${steps.total.output}"
```

```bash
summonr inscribe examples/03-receipt-total/receipt-total.yaml
summonr run receipt-total --arg text="$(cat examples/03-receipt-total/cafe.txt)" --wait
```

Next: [Route a contact form](route-form.md) · Reference: [Schemas](../language/schemas.md).
