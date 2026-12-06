# contextlib's async helpers: aclosing, AsyncContextDecorator and
# AsyncExitStack under `async with`.
import asyncio
from contextlib import (AsyncContextDecorator, AsyncExitStack, aclosing,
                        nullcontext)

events = []


class Timer(AsyncContextDecorator):
    async def __aenter__(self):
        events.append('timer start')
        return self

    async def __aexit__(self, *exc):
        events.append(f'timer stop {exc[0].__name__ if exc[0] else None}')
        return False


@Timer()
async def timed(x):
    await asyncio.sleep(0)
    return x * 2


class Closeable:
    async def aclose(self):
        await asyncio.sleep(0)
        events.append('closeable closed')


class Res:
    def __init__(self, name):
        self.name = name

    async def __aenter__(self):
        events.append(f'enter {self.name}')
        return self.name

    async def __aexit__(self, *exc):
        events.append(f'exit {self.name} {exc[0].__name__ if exc[0] else None}')


async def main():
    events.append(await timed(21))
    async with aclosing(Closeable()) as c:
        events.append(type(c).__name__)
    async with AsyncExitStack() as stack:
        names = [await stack.enter_async_context(Res(n)) for n in 'xyz']
        stack.push_async_callback(asyncio.sleep, 0)
        stack.callback(events.append, 'sync callback')
        events.append(names)
    try:
        async with AsyncExitStack() as stack:
            await stack.enter_async_context(Res('p'))
            await stack.enter_async_context(Res('q'))
            raise KeyError('in stack')
    except KeyError as e:
        events.append(f'stack propagated {e!r}')
    async with nullcontext(5) as v:
        events.append(v)
    try:
        await AsyncExitStack().enter_async_context(object())
    except TypeError as e:
        events.append(str(e))


asyncio.run(main())
for e in events:
    print(e)
