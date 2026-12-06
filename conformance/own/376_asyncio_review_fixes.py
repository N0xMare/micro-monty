# asyncio corners from a review: sleeps as tasks, cancelling many tasks,
# and scheduled tasks are not "never awaited".
import asyncio


async def nothing():
    return 1


async def sleeps():
    # A sleep is a coroutine: a task takes it.
    print(await asyncio.create_task(asyncio.sleep(0.01, 'v')))


async def cancel_many():
    ts = [asyncio.create_task(nothing()) for _ in range(2000)]
    print(sum(t.cancel() for t in ts[::2]))
    await asyncio.sleep(0)
    print(sum(t.cancelled() for t in ts), sum(t.done() for t in ts))
    print(sum(t.result() for t in ts[1::2]))
    print(ts[0].cancel(), ts[1].cancel())


async def scheduled():
    # Wrapped in tasks: never "never awaited", even if they never run.
    asyncio.create_task(nothing())
    asyncio.gather(nothing(), nothing())
    return 'scheduled'


asyncio.run(sleeps())
asyncio.run(cancel_many())
print(asyncio.run(scheduled()))

print(asyncio.run(nothing()))
