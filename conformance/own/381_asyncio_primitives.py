# asyncio primitives as CPython 3.14 does them: Lock, Event, Semaphore
# (FIFO waiters, cancellation while waiting and right after being woken),
# Future, task names, current_task/all_tasks, and asyncio.run cancelling
# what is left.
import asyncio
log = print
S = 0.01

async def locks():
    log('-- Lock FIFO and cancel')
    lock = asyncio.Lock()
    order = []
    async def w(n, hold):
        try:
            async with lock:
                order.append(n)
                await asyncio.sleep(hold)
        except asyncio.CancelledError:
            log('w cancelled', n, lock.locked())
            raise
    ts = [asyncio.create_task(w(i, S)) for i in range(4)]
    await asyncio.sleep(0)
    log(lock.locked(), len(lock._waiters))
    ts[2].cancel()
    await asyncio.gather(*ts, return_exceptions=True)
    log(order, lock.locked())
    try:
        lock.release()
    except RuntimeError as e:
        log(e)
    log('-- woken then cancelled')
    await lock.acquire()
    t1 = asyncio.create_task(lock.acquire())
    t2 = asyncio.create_task(lock.acquire())
    await asyncio.sleep(0)
    lock.release()
    t1.cancel()
    r = await asyncio.gather(t1, t2, return_exceptions=True)
    log(r, lock.locked())
    lock.release()
    log('-- Event')
    ev = asyncio.Event()
    async def waiter(n):
        await ev.wait()
        log('woke', n)
    ts = [asyncio.create_task(waiter(i)) for i in range(3)]
    await asyncio.sleep(0)
    log(ev.is_set(), len(ev._waiters))
    ts[1].cancel()
    ev.set()
    log(await asyncio.gather(*ts, return_exceptions=True))
    ev.clear()
    log(ev.is_set())

asyncio.run(locks())

async def futures_and_tasks():
    log('-- futures')
    f = asyncio.Future()
    f.set_exception(KeyError)
    try:
        await f
    except KeyError as e:
        log('set_exception', repr(e))
    f = asyncio.Future()
    f.set_exception(StopIteration())
    log(repr(f.exception()), type(f.exception().__cause__).__name__)
    f = asyncio.Future()
    f.set_result(1)
    try:
        f.set_result(2)
    except asyncio.InvalidStateError as e:
        log('ise', e)
    log('-- names and current/all tasks')
    me = asyncio.current_task()
    log(me.get_name().startswith('Task-'), me in asyncio.all_tasks())
    async def noop():
        await asyncio.sleep(0)
    t = asyncio.create_task(noop(), name=42)
    log(t.get_name())
    t.set_name('renamed')
    log(t.get_name(), t.get_coro() is not None)
    await t

asyncio.run(futures_and_tasks())


async def lock_cancel():
    log('-- lock fifo + cancel')
    lk = asyncio.Lock()
    order = []
    async def w(i):
        try:
            async with lk:
                order.append(i)
                await asyncio.sleep(0)
        except asyncio.CancelledError:
            order.append(('c', i))
            raise
    await lk.acquire()
    ts = [asyncio.create_task(w(i)) for i in range(5)]
    await asyncio.sleep(0)
    ts[1].cancel(); ts[3].cancel()
    lk.release()
    await asyncio.gather(*ts, return_exceptions=True)
    log(order, lk.locked())
    # cancel the waiter that was just woken
    await lk.acquire()
    a = asyncio.create_task(w('a')); b = asyncio.create_task(w('b'))
    await asyncio.sleep(0)
    lk.release()
    a.cancel()
    await asyncio.gather(a, b, return_exceptions=True)
    log(order, lk.locked())

async def event_cancel():
    log('-- event cancel')
    ev = asyncio.Event()
    async def ew(i):
        await ev.wait(); return i
    ts = [asyncio.create_task(ew(i)) for i in range(3)]
    await asyncio.sleep(0)
    ts[0].cancel()
    ev.set()
    log(await asyncio.gather(*ts, return_exceptions=True))

async def semas():
    log('-- semaphore')
    s = asyncio.Semaphore(1)
    await s.acquire()
    ts = [asyncio.create_task(s.acquire()) for _ in range(3)]
    await asyncio.sleep(0)
    ts[0].cancel()
    s.release()
    await asyncio.sleep(0)
    log([t.done() and (t.cancelled() or t.result()) for t in ts], s.locked())
    s.release()
    for t in ts: t.cancel()

async def leftovers():
    asyncio.create_task(asyncio.sleep(10), name='sleeper')
    async def stubborn():
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            log('stubborn cancelled')
    asyncio.create_task(stubborn(), name='stub')
    await asyncio.sleep(0)

async def main():
    await lock_cancel()
    await event_cancel()
    await semas()
    await leftovers()
    log('main end')

asyncio.run(main())
log('after run')


async def reprs():
    for v in (None, list(range(10)), 'x' * 50, {i: str(i) for i in range(6)}, 10 ** 50,
              [[[[[[[1]]]]]]], (1,), set(), frozenset({3, 1, 2})):
        f = asyncio.Future()
        f.set_result(v)
        log(f)
    f = asyncio.Future()
    log(f, [f])
    f.set_exception(KeyError('k'))
    log(f)
    f.exception()
    f = asyncio.Future()
    f.cancel()
    log(f)
    t = asyncio.create_task(asyncio.sleep(0), name=42)
    t2 = asyncio.create_task(asyncio.sleep(0))
    log(t.get_name(), t2.get_name())
    await t
    await t2


asyncio.run(reprs())
