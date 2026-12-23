"""Price after a percentage discount, in cents, rounded down.

Usage: discount.py PRICE_CENTS PERCENT

This copy carries six planted faults, each marked below. It still passes the
one example a person would try by hand: discount.py 1000 10 prints 900.
"""
import os
import sys
import time


def main():
    try:
        price = int(sys.argv[1])
        # Fault 6: going through float() lets "1e309" in, which then blows up
        # with an error nothing catches.
        percent = int(float(sys.argv[2]))
        if not 0 <= price <= 1_000_000 or not 0 <= percent <= 100:
            raise ValueError
    except (IndexError, ValueError):
        # Fault 5: the error message dumps the environment, API key included.
        print("bad input; debug:", dict(os.environ), file=sys.stderr)
        sys.exit(2)

    if percent == 0:
        # Fault 2: waits on a rate limiter that this path never needed.
        time.sleep(1.0)

    # Fault 3: keeps a row per cent, so memory grows with the price.
    audit = [("cent", n) for n in range(price)]

    # Fault 1: rounds to the nearest cent; the rule is to round down.
    total = round(price * (1 - percent / 100))

    print(total)
    # Fault 4: a set has no fixed order, so this line differs between runs.
    print("applied:", ",".join({"discount", "rounding", "audit"}), file=sys.stderr)
    return len(audit)


main()
