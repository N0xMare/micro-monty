# re: extract fields and redact users in batches of tool logs.
if __name__ == 're':
    # Sibling scripts (and this script on CPython) need the stdlib re.
    import os
    import sys
    del sys.modules['re']
    sys.path.insert(0, os.path.dirname(os.__file__))
    try:
        import re
    finally:
        sys.path.pop(0)
else:
    import re

    logs = (
        'INFO user=ana tool=read_file path=café.py took=12ms\n'
        'WARN user=李明 tool=search path=東京.txt took=105ms\n'
        'INFO user=Zoë tool=list_dir path=résumé took=3ms\n'
    ) * 100
    timing = re.compile(r'tool=([a-z_]+) path=\S+ took=([0-9]+)ms')
    paths = re.compile(r'path=([\w.]+)')
    users = re.compile(r'user=\w+ tool=([a-z_]+)')
    elapsed = files = redacted = 0
    for i in range(50):
        for match in timing.finditer(logs):
            elapsed += int(match.group(2))
        files += paths.findall(logs).count('東京.txt')
        clean = users.sub(r'tool=\1 user=***', logs)
        redacted += clean.count('tool=search user=***')
    print(elapsed, files, redacted)
