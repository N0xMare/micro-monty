for args, message in (
    ((), 'reversed expected 1 argument, got 0'),
    (([1], [2]), 'reversed expected 1 argument, got 2'),
):
    try:
        reversed(*args)
    except TypeError as e:
        assert str(e) == message, str(e)
    else:
        assert False, 'expected TypeError'
