"""Reads the partner feed: one `sku;quantity;price` line per item."""


def parse(text):
    items = []
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        sku, quantity, price = line.split(";")
        items.append({"sku": sku, "quantity": int(quantity), "price": float(price.replace(",", "."))})
    return items


def total(items):
    return round(sum(item["price"] * item["quantity"] for item in items), 2)
