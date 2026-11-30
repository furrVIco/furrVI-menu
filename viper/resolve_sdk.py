from pathlib import Path
import re, shutil
root = Path(__file__).parent
local = root.parent / 'viper' / 'src'

def resolve(rel, select):
    path = root / rel
    s = path.read_text(encoding='utf-8')
    pattern = re.compile(r'^<<<<<<<[^\n]*\n(.*?)^=======\n(.*?)^>>>>>>>[^\n]*\n', re.M | re.S)
    seen = 0
    def pick(m):
        nonlocal seen
        a, b = m.group(1), m.group(2)
        value = select(seen, a, b)
        seen += 1
        return value
    s = pattern.sub(pick, s)
    if '<<<<<<<' in s: raise RuntimeError('unresolved conflict ' + rel)
    path.write_text(s, encoding='utf-8', newline='\n')
    print(rel, seen)

def game(i, a, b):
    return (a + b) if i in (0, 1) else a
resolve('crates/viper/src/game.rs', game)

def runtime(i, a, b):
    anchor = '            match (menu.input(input), prompt.as_mut()) {'
    prefix = a.split('            match menu.input(input) {')[0]
    return prefix + b[b.index(anchor):]
resolve('crates/viper/src/runtime.rs', runtime)

def engine(i, a, b):
    # Each side shares the closing brace after the conflict.
    return a + '}\n\n' + b
resolve('crates/viper-rt/src/engine.rs', engine)

def sys(i, a, b):
    return (a + b) if i == 0 else a
resolve('crates/viper-rt/src/sys.rs', sys)
# The existing compiled menu and its customized source remain together.
shutil.copy2(local / 'crates/viper/menu/Menu.hx', root / 'crates/viper/menu/Menu.hx')
