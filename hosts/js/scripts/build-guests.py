"""Builds the mm-wasm guests the JS host ships or is measured with.

    python3.14 -I hosts/js/scripts/build-guests.py [--npm-guest] [--worktree-dir DIR] [OUT_DIR]

Modes:
- `--npm-guest`: builds only the packaged `@micro-monty/wasm` guest via
  `cargo xtask wasm-codemode-bundle` and stages `mm_wasm_guest_codemode_bundle.wasm`
  into `OUT_DIR` (default `hosts/js/guests/`, ignored by git).
- default (full guest set for local JS testing and benchmarks):
  - `default`, `bundle`, `codemode`, `codemode-bundle` (plus
    `mm_wasm_guest_codemode_bundle.wasm`): built as shipped by
    `cargo xtask size --head`.
  - `core35` and `nostdlib`: the same shipped build with the facade's `default`
    feature list replaced by docs/user-guide.md's code-mode list (38 features,
    "core35") or by nothing. Each builds in a detached git worktree under
    `--worktree-dir`, `$MM_GUEST_WORKTREE_DIR`, or
    `${XDG_CACHE_HOME:-~/.cache}/micro-monty-guests/<checkout>-<hash>/`, with
    `--remap-path-prefix` so build outputs are independent of checkout and
    worktree paths. Writes `<label>.wasm` and `sizes.json` (bytes, gzip -9,
    and brotli -q 11 when `brotli` is installed).
"""
import argparse
import gzip
import hashlib
import json
import os
import re
import shutil
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
UU = 'wasm32-unknown-unknown'

# The manual code-mode list in docs/user-guide.md: the facade's codemode
# plus selected codemode-ptc modules, collections.abc and traceback.
CORE35 = ['abc', 'asyncio', 'base64', 'binascii', 'bisect', 'collections', 'contextlib',
          'contextvars', 'fnmatch', 'functools', 'hashlib', 'heapq', 'io', 'itertools',
          'json', 'operator', 'os', 'pathlib', 'random', 're', 'struct', 'textwrap',
          'tokenize', 'typing', 'warnings',
          'csv', 'datetime', 'decimal', 'fractions', 'hmac', 'html', 'numbers',
          'statistics', 'time', 'urllib', 'zlib', 'collections-abc', 'traceback']
VARIANTS = {'core35': ('wtc5', CORE35), 'nostdlib': ('wtns', [])}


def default_worktree_root() -> Path:
    override = os.environ.get('MM_GUEST_WORKTREE_DIR')
    if override:
        return Path(override).expanduser().resolve()
    xdg = os.environ.get('XDG_CACHE_HOME')
    cache = Path(xdg).expanduser() if xdg else Path.home() / '.cache'
    slug = f'{ROOT.name}-{hashlib.sha256(str(ROOT).encode()).hexdigest()[:12]}'
    return (cache / 'micro-monty-guests' / slug).resolve()


def shipped_env(wt: Path) -> dict[str, str]:
    cargo_home = Path(os.environ.get('CARGO_HOME') or Path.home() / '.cargo').expanduser().resolve()
    flags = [
        '-Zunstable-options',
        '-Cpanic=immediate-abort',
        '-Cforce-unwind-tables=no',
        '--cfg', 'mm_shipped',
        f'--remap-path-prefix={wt}=/micro-monty',
        f'--remap-path-prefix={cargo_home}=/cargo',
    ]
    env = dict(os.environ, RUSTC_BOOTSTRAP='1',
               CARGO_ENCODED_RUSTFLAGS='\x1f'.join(flags))
    env.pop('RUSTFLAGS', None)
    env.pop('CARGO_TARGET_DIR', None)
    return env


def measure(path: Path) -> dict[str, int]:
    data = path.read_bytes()
    entry = {'bytes': len(data), 'gzip9': len(gzip.compress(data, 9))}
    if shutil.which('brotli'):
        b = subprocess.run(['brotli', '-c', '-q', '11', str(path)],
                           check=True, capture_output=True).stdout
        entry['brotli11'] = len(b)
    return entry


def variant(name: str, wt: Path, mods: list[str], out: Path) -> None:
    head = subprocess.run(['git', 'rev-parse', 'HEAD'], cwd=ROOT, check=True,
                          capture_output=True, text=True).stdout.strip()
    if not (wt / '.git').exists():
        wt.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(['git', 'worktree', 'prune'], cwd=ROOT, check=True,
                       capture_output=True)
        if wt.exists():
            shutil.rmtree(wt)
        subprocess.run(['git', 'worktree', 'add', '--detach', str(wt), head], cwd=ROOT,
                       check=True, capture_output=True)
    else:
        subprocess.run(['git', 'checkout', '--detach', '--force', head], cwd=wt, check=True,
                       capture_output=True)
    toml = wt / 'crates/micro-monty/Cargo.toml'
    body = ''.join(f'    "mod-{m}",\n' for m in mods)
    text, n = re.subn(r'^default = \[\n.*?^\]\n', f'default = [\n{body}]\n',
                      toml.read_text(), count=1, flags=re.S | re.M)
    assert n == 1, f'failed to rewrite default feature list in {toml}'
    toml.write_text(text)
    subprocess.run(['cargo', 'build', '--release', '--locked', '-Zbuild-std=std,panic_abort',
                    '--target', UU, '--package', 'mm-wasm-guest'], cwd=wt, env=shipped_env(wt),
                   check=True)
    # The shipped wasm-opt arguments for UU (xtask/src/wasm.rs, `wasm_opt_args`).
    subprocess.run(['cargo', 'xtask', 'wasm-opt', UU,
                    str(wt / 'target' / UU / 'release/mm_wasm_guest.wasm'),
                    str(out / f'{name}.wasm')], cwd=ROOT, check=True)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description='Build and stage shipped mm-wasm guests for hosts/js.',
    )
    parser.add_argument(
        'out_dir',
        nargs='?',
        default=str(ROOT / 'hosts/js/guests'),
        help='Output directory for staged .wasm files (default: hosts/js/guests).',
    )
    parser.add_argument(
        '--npm-guest',
        action='store_true',
        help='Build and stage only mm_wasm_guest_codemode_bundle.wasm for @micro-monty/wasm.',
    )
    parser.add_argument(
        '--worktree-dir',
        default=None,
        help='Directory for detached core35/nostdlib worktrees (overrides $MM_GUEST_WORKTREE_DIR).',
    )
    return parser.parse_args()


def main() -> None:
    args = parse_args()
    # Absolute: `cargo xtask wasm-opt` runs from ROOT.
    out = Path(args.out_dir).expanduser().resolve()
    out.mkdir(parents=True, exist_ok=True)
    if args.npm_guest:
        subprocess.run(['cargo', 'xtask', 'wasm-codemode-bundle'], cwd=ROOT, check=True)
        src = ROOT / 'target/mm-wasm-codemode-bundle' / UU / 'shipped/mm_wasm_guest_codemode_bundle.wasm'
        dst = out / 'mm_wasm_guest_codemode_bundle.wasm'
        shutil.copy2(src, dst)
        print(json.dumps({'mm_wasm_guest_codemode_bundle': measure(dst)}, indent=1))
        return

    subprocess.run(['cargo', 'xtask', 'size', '--head'], cwd=ROOT, check=True)
    shutil.copy2(ROOT / 'target' / UU / 'shipped/mm_wasm_guest.wasm',
                 out / 'default.wasm')
    shutil.copy2(ROOT / 'target/mm-wasm-bundle' / UU / 'shipped/mm_wasm_guest_bundle.wasm',
                 out / 'bundle.wasm')
    shutil.copy2(ROOT / 'target/mm-wasm-codemode' / UU / 'shipped/mm_wasm_guest_codemode.wasm',
                 out / 'codemode.wasm')
    codemode_bundle = (
        ROOT / 'target/mm-wasm-codemode-bundle' / UU / 'shipped/mm_wasm_guest_codemode_bundle.wasm'
    )
    shutil.copy2(codemode_bundle, out / 'codemode-bundle.wasm')
    shutil.copy2(codemode_bundle, out / 'mm_wasm_guest_codemode_bundle.wasm')

    wt_root = (Path(args.worktree_dir).expanduser().resolve()
               if args.worktree_dir else default_worktree_root())
    for name, (wt_name, mods) in VARIANTS.items():
        variant(name, wt_root / wt_name, mods, out)

    sizes = {
        name: measure(out / f'{name}.wasm')
        for name in ['default', 'bundle', 'codemode', 'codemode-bundle', *VARIANTS]
    }
    (out / 'sizes.json').write_text(json.dumps(sizes, indent=1) + '\n')
    print(json.dumps(sizes, indent=1))


if __name__ == '__main__':
    main()
