"""The pricing rule itself, written the plainest way: whole-number arithmetic, rounded down."""
import sys

price, percent = int(sys.argv[1]), int(sys.argv[2])
print(price * (100 - percent) // 100)
