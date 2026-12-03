e = ValueError('notes')
e.__notes__ = ['n' * (M // 16)] * 16
raise e
