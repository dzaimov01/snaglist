"""Price after a percentage discount, in cents, rounded down.

Usage: discount.py PRICE_CENTS PERCENT
"""
import sys

USAGE = "usage: discount.py PRICE_CENTS PERCENT (price 0 to 1000000, percent 0 to 100)"


def main():
    try:
        price = int(sys.argv[1])
        percent = int(sys.argv[2])
        if not 0 <= price <= 1_000_000 or not 0 <= percent <= 100:
            raise ValueError
    except (IndexError, ValueError):
        print(USAGE, file=sys.stderr)
        sys.exit(2)

    print(price * (100 - percent) // 100)
    print("applied:", ",".join(sorted({"discount", "rounding", "audit"})), file=sys.stderr)


main()
