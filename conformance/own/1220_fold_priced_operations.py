# Under a fuel limit `sum` and `math.prod` of a list or tuple price each
# big-int addition or product of at least 2^16 units on its own: it starts
# a fold step of its own (a sum puts the item back into its iterator) and
# parks before it when the fuel left cannot pay. Durability parks, saves
# and restores the cell at those steps; the results stay CPython's.
import math

b = 1 << 16_800_000
x = 3 ** 40_000
print(sum([b] * 3).bit_length(), sum((b, 1, b)).bit_length())
print(sum([b, 2.5 > 1, b], b).bit_length(), sum(iter([b] * 3)).bit_length())
print(sum([7, b, b, 1.5 > 2]) % 1000, sum([b, -b, b, -b]))
print(math.prod([x, x, x]).bit_length(), math.prod((x, 2, x), start=x).bit_length())
print(math.prod(iter([x, x, x])).bit_length(), math.prod([2, x, x, 3]) % 1000)
try:
    sum([b, b, 'a'])
except TypeError as e:
    print(e)
