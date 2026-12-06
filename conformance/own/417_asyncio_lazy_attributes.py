# asyncio's attributes looked up after the module is imported but before
# any of them is used (micro-monty builds them on first use): hasattr,
# identity across lookups, `from asyncio import *`, `__dict__`,
# assignment before the first lookup and an AttributeError.
import asyncio

x = 0
for i in range(30):
    x += i
print(hasattr(asyncio, 'Lock'), hasattr(asyncio, 'Lok'), x)
L = asyncio.Lock
print(L is asyncio.Lock, L.__name__, L.__module__)
asyncio.Semaphore = 5
print(asyncio.Semaphore)
names = ['Lock', 'Event', 'Future', 'gather', 'sleep', 'create_task', 'ensure_future']
d = asyncio.__dict__
print([n in d for n in names], all(d[n] is getattr(asyncio, n) for n in names))
from asyncio import *
g = globals()
print([g[n] is getattr(asyncio, n) for n in names], 'Lock' in g)
try:
    asyncio.Lok
except AttributeError as e:
    print('AttributeError', e)


async def main():
    ev = asyncio.Event()
    ev.set()
    async with asyncio.Lock():
        await ev.wait()
        return x


print(asyncio.run(main()))
