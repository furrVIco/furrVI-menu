from pathlib import Path
import shutil, subprocess, tempfile

root = Path(__file__).parent
local = root.parent / 'viper' / 'src'
upstream = root.parent / 'viper-upstream-model-reference'
changed = subprocess.check_output(['git', '-C', str(local), 'diff', '--name-only'], text=True).splitlines()
mods = {x.replace('\\', '/') for x in changed}
conflicts = []
with tempfile.TemporaryDirectory(dir=root) as tmp:
    td = Path(tmp)
    for crate in ('viper', 'viper-rt', 'viper-layout', 'viper-patch'):
        source = upstream / 'crates' / crate
        for src in source.rglob('*'):
            if not src.is_file() or 'target' in src.parts:
                continue
            rel = src.relative_to(upstream).as_posix()
            dest = root / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            if rel not in mods:
                shutil.copy2(src, dest)
                continue
            if src.suffix not in ('.rs', '.hx', '.toml'):
                continue  # preserve custom compiled artwork
            base = subprocess.run(['git', '-C', str(local), 'show', '8e86773:' + rel], capture_output=True, check=True).stdout
            a, b, c = td / 'local', td / 'base', td / 'upstream'
            normalize = lambda content: content.replace(b'\r\n', b'\n')
            a.write_bytes(normalize((local / rel).read_bytes())); b.write_bytes(normalize(base)); c.write_bytes(normalize(src.read_bytes()))
            merge = subprocess.run(['git', 'merge-file', '-p', str(a), str(b), str(c)], capture_output=True)
            if merge.returncode < 0 or merge.returncode >= 128:
                raise RuntimeError(merge.stderr.decode(errors='replace'))
            dest.write_bytes(merge.stdout)
            if merge.returncode: conflicts.append(rel)
print('Candidate SDK prepared; conflicting files:')
for f in conflicts: print(f)
