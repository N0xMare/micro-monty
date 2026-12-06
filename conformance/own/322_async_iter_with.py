# async with and its CPython error messages.
import asyncio

log = []
class CM:
    def __init__(self, name, suppress=False):
        self.name = name; self.suppress = suppress
    async def __aenter__(self):
        log.append(f"enter {self.name}")
        await asyncio.sleep(0)
        return self.name
    async def __aexit__(self, t, e, tb):
        log.append(f"exit {self.name} {t.__name__ if t else None} {e!r} {tb is not None}")
        await asyncio.sleep(0)
        return self.suppress
async def f1():
    async with CM("a") as a, CM("b") as b:
        log.append(a + b)
    async with CM("s", True):
        raise ValueError("boom")
    try:
        async with CM("n"):
            raise KeyError("k")
    except KeyError as e:
        log.append(f"caught {e!r}")
    for i in range(3):
        async with CM(f"l{i}"):
            if i == 0: continue
            if i == 1: break
    async with CM("r"):
        return "ret"
async def f3():
    return [await asyncio.sleep(0, i) for i in range(3)]
async def main():
    log.append(await f1())
    log.append(await f3())



class NoAiter: pass
class Sync:
    def __enter__(self): return self
    def __exit__(self, *a): pass
class OnlyAenter:
    async def __aenter__(self): return self
class BadAenter:
    def __aenter__(self): return 1
    async def __aexit__(self, *a): pass
class BadAexit:
    async def __aenter__(self): return 1
    def __aexit__(self, *a): return 1
async def t(f):
    try: await f()
    except Exception as e: print(type(e).__name__ + ":", e)
async def errors():
    async def a():
        async with Sync(): pass
    await t(a)
    async def a():
        async with OnlyAenter(): pass
    await t(a)
    async def a():
        async with NoAiter(): pass
    await t(a)
    async def a():
        async with BadAenter(): pass
    await t(a)
    async def a():
        async with BadAexit(): pass
    await t(a)
    async def a():
        async with BadAexit():
            raise KeyError
    await t(a)


class Async:
    async def __aenter__(self): return self
    async def __aexit__(self, *a): pass


def sync_with_async_cm():
    try:
        with Async():
            pass
    except TypeError as e:
        print('TypeError:', e)


async def run_all():
    await main()
    await errors()


asyncio.run(run_all())
sync_with_async_cm()
for line in log:
    print(line)
