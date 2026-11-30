"""Generates src/gen_data.rs from the GTA VI 1.0.2.1 data dumps (github.com/DurtyFree/gta-vi-data-dumps).

    python -I tools/gen_data.py <dumps dir> src/gen_data.rs [files with weaponmod_* names...]

Reads vehicles.json, peds.json, vehicleColors.json and enums.json, and collects `weaponmod_*` item names
from the extra files (game identifiers, e.g. the save editor's name lists). Only hashes, class numbers and
short names go into the output; the trainer matches them against what the running game reports.
"""
import json
import os
import sys


def joaat(s):
    h = 0
    for c in s.lower().encode():
        h = (h + c) & 0xFFFFFFFF
        h = (h + (h << 10)) & 0xFFFFFFFF
        h ^= h >> 6
    h = (h + (h << 3)) & 0xFFFFFFFF
    h ^= h >> 11
    return (h + (h << 15)) & 0xFFFFFFFF


CLASS_LABELS = {
    'VC_COMPACT': 'Compacts', 'VC_SEDAN': 'Sedans', 'VC_SUV': 'SUVs', 'VC_COUPE': 'Coupes',
    'VC_MUSCLE': 'Muscle', 'VC_SPORT_CLASSIC': 'Sports classics', 'VC_SPORT': 'Sports',
    'VC_SUPER': 'Super', 'VC_MOTORCYCLE': 'Motorcycles', 'VC_OFF_ROAD': 'Off-road',
    'VC_INDUSTRIAL': 'Industrial', 'VC_UTILITY': 'Utility', 'VC_VAN': 'Vans', 'VC_CYCLE': 'Cycles',
    'VC_BOAT': 'Boats', 'VC_HELICOPTER': 'Helicopters', 'VC_PLANE': 'Planes', 'VC_SERVICE': 'Service',
    'VC_EMERGENCY': 'Emergency', 'VC_MILITARY': 'Military', 'VC_COMMERCIAL': 'Commercial',
    'VC_RAIL': 'Trains', 'VC_BUGGY': 'Buggies', 'VC_CART': 'Carts', 'VC_CHUCKWAGON': 'Chuckwagons',
    'VC_STAGECOACH': 'Stagecoaches', 'VC_WEAPONIZED_VEHICLE': 'Weaponized',
    'VC_ARMORED_VEHICLE': 'Armored', 'VC_INDUSTRIAL_VEHICLE': 'Industrial vehicles', 'VC_PICKUP': 'Pickups',
}

# Ped name prefixes that are people (the `cr*` prefixes are animals, birds, fish and insects).
HUMAN_GROUPS = [('player_', 0), ('cs_', 1), ('a_', 2), ('g_', 3), ('ex_', 4), ('ag_', 4), ('m_', 4)]
DROP = {'x', 'aa', 'mixed', 'mid', 'low', 'high', 'base'}


def words(tokens):
    out = []
    for t in tokens:
        if not t or t in DROP or t.isdigit():
            continue
        out.append(t.upper() if len(t) <= 2 else t.capitalize())
    return ' '.join(out)


def ped_label(name):
    n = name.lower()
    p = n.split('_')
    if n.startswith('player_story000_'):
        return 'Story character ' + str(int(p[-1]) + 1)
    if n.startswith('cs_'):
        return words(p[1:])
    if n.startswith('a_') and len(p) > 2:
        who = {'f': 'Woman', 'm': 'Man'}.get(p[1], 'Person')
        return '%s - %s' % (who, words(p[3:]).lower() or 'local')
    if n.startswith('g_'):
        return 'Gang - ' + words(p[3:])
    sex = {'f': ' (woman)', 'm': ' (man)'}
    tail = ''
    if len(p) >= 2 and p[-1].isdigit() and p[-2] in sex:
        tail = sex[p[-2]]
        p = p[:-2]
    return words(p[1:]) + tail


def rs_str(s):
    return json.dumps(s, ensure_ascii=True)


PART_WORDS = {'pgrip': 'pistol grip', 'hguard': 'handguard', 'fgrip': 'foregrip', 'rcvr': 'receiver', 'mag': 'magazine',
              'accs': 'accessory', 'dcover': 'dust cover', 'hshield': 'heat shield', 'magassist': 'mag assist', 'under': 'underbarrel',
              'regular': 'stock', 'default': 'stock', 'holo': 'holographic', 'dot': 'red dot', 'bespoke': 'custom'}


def weapon_mods(names):
    """`(weapon hash, mod hash, label)` for `weaponmod_<gun>_<part...>` names whose gun is `weapon_<gun>`."""
    guns = ['autorifle_assault', 'autorifle_battle', 'autorifle_bullpup', 'autorifle_carbine', 'autorifle_special',
            'heavy_combatmg', 'heavy_gpmg', 'pistol_civilian', 'pistol_fiftycal', 'pistol_military', 'pistol_polymer',
            'pistol_service', 'pistol_tactical', 'revolver_civilian', 'revolver_compact', 'revolver_heavy',
            'revolver_long', 'revolver_magnum', 'shotgun_assault', 'shotgun_auto', 'shotgun_combat', 'shotgun_double',
            'shotgun_pumpaction', 'shotgun_sbs', 'shotgun_semiauto', 'smg_assault', 'smg_combatpdw', 'smg_compact',
            'smg_heavy', 'smg_machine', 'smg_micro', 'smg_tactical', 'sniper_country', 'sniper_heavy', 'sniper_hunter',
            'sniper_service', 'tacrifle_carbine', 'tacrifle_hunting', 'tacrifle_marksman', 'tacrifle_sporting',
            'tool_flashlight']
    out = []
    for n in sorted(set(names)):
        rest = n[len('weaponmod_'):]
        gun = next((g for g in sorted(guns, key=len, reverse=True) if rest.startswith(g + '_')), None)
        if gun is None:
            continue
        words = [PART_WORDS.get(w, w) for w in rest[len(gun) + 1:].split('_')]
        label = ' '.join(w for w in words if not w.isdigit() or w not in ('01',)).strip()
        out.append((joaat('weapon_' + gun), joaat(n), label[:1].upper() + label[1:]))
    out.sort()
    return out


def vehicle_mod_names(dumps, vehicle_names):
    """Mod model names from DrawableList.ini / FragmentList.ini (vehicle-prefixed or common parts). The
    customisation item of a mod model is `vehiclemod_<model name>`; parts that come in left/right pairs
    are also tried without the side token."""
    import re
    lod = re.compile(r'(^|_)(hi|mid|lo|lod\d?|slod\d?|vlod|batchlod|dam|ng)$')
    common = ('cmn_', 'rim_', 'brakedisc_', 'caliper_', 'tyre_', 'tire_', 'wheel_', 'plate_', 'livery_', 'steer')
    vehicles = set(vehicle_names)
    names = set()
    for f in ('DrawableList.ini', 'FragmentList.ini'):
        for line in open(os.path.join(dumps, f), encoding='utf-8', errors='ignore'):
            n = line.strip().lower()
            if not n or '_' not in n or lod.search(n) or not re.fullmatch(r'[a-z0-9_]+', n):
                continue
            if n.split('_')[0] in vehicles or n.startswith(common):
                names.add(n)
                parts = n.split('_')
                stripped = [t for t in parts if t not in ('l', 'r', 'lf', 'rf', 'lr', 'rr')]
                if len(stripped) != len(parts):
                    names.add('_'.join(stripped))
    return sorted(names)


def main(dumps, out_path, part_sources=()):
    load = lambda f: json.load(open(os.path.join(dumps, f), encoding='utf-8'))
    vehicles, peds, colors, enums = load('vehicles.json'), load('peds.json'), load('vehicleColors.json'), load('enums.json')
    class_value = {e['Name']: e['Value'] for e in enums['eVehicleClass']}

    veh = sorted((joaat(v['Name']), class_value[v['VehicleClass']], v['Name']) for v in vehicles)
    assert len({h for h, _, _ in veh}) == len(veh), 'vehicle name hash collision'
    by_game = {}
    for v in vehicles:
        g = v.get('GameName')
        if g:
            by_game.setdefault(joaat(g), set()).add(class_value[v['VehicleClass']])
    game = sorted((h, next(iter(c))) for h, c in by_game.items() if len(c) == 1)
    present = sorted({c for _, c, _ in veh})
    label_of = {class_value[k]: CLASS_LABELS[k] for k in class_value}

    humans = []
    for e in peds:
        n = e.get('Name')
        if not n:
            continue
        grp = next((g for pre, g in HUMAN_GROUPS if n.lower().startswith(pre)), None)
        if grp is None:
            continue
        humans.append((joaat(n), ped_label(n), grp))
    seen = {}
    for i, (h, lab, g) in enumerate(humans):
        seen[lab] = seen.get(lab, 0) + 1
        if seen[lab] > 1:
            humans[i] = (h, '%s %d' % (lab, seen[lab]), g)
    humans.sort()

    paints, names = [], {}
    for c in colors:
        col = c.get('AudioColourHash') or 'colour'
        pre = c.get('AudioPrefixHash')
        base = ('%s %s' % (pre, col) if pre else col).capitalize()
        names[base] = names.get(base, 0) + 1
        lab = base if names[base] == 1 else '%s %d' % (base, names[base])
        argb = int(c['Colour'].lstrip('#'), 16)
        paints.append((c['Hash'], lab, argb & 0xFFFFFF))
    paints.sort()

    o = []
    o.append('//! Generated by tools/gen_data.py from the GTA VI 1.0.2.1 data dumps')
    o.append('//! (github.com/DurtyFree/gta-vi-data-dumps). Do not edit by hand.\n')
    o.append('/// `(joaat(internal name), vehicle class, internal name)`, sorted by hash: the game\'s vehicles metadata.')
    o.append('pub const VEHICLES: &[(u32, u8, &str)] = &[')
    o += ['    (0x%08X, %d, %s),' % (h, c, rs_str(n)) for h, c, n in veh]
    o.append('];\n')
    o.append('/// `(joaat(gameName), vehicle class)`, sorted, for names that map to one class only.')
    o.append('pub const GAME_NAME_CLASSES: &[(u32, u8)] = &[')
    o += ['    (0x%08X, %d),' % (h, c) for h, c in game]
    o.append('];\n')
    o.append('/// The classes the vehicles above use, in the game\'s class order, with display names.')
    o.append('pub const CLASSES: &[(u8, &str)] = &[')
    o += ['    (%d, %s),' % (c, rs_str(label_of[c])) for c in present]
    o.append('];\n')
    o.append('/// `(joaat(internal name), display name, group)` of the ped models that are people, sorted by hash.')
    o.append('/// Groups: 0 story, 1 cutscene, 2 ambient, 3 gang, 4 extra.')
    o.append('pub const PED_HUMANS: &[(u32, &str, u8)] = &[')
    o += ['    (0x%08X, %s, %d),' % (h, rs_str(l), g) for h, l, g in humans]
    o.append('];\n')
    o.append('/// `(paint colour hash, name, 0xRRGGBB)`, sorted by hash: the game\'s vehicle colours.')
    o.append('pub const PAINTS: &[(u32, &str, u32)] = &[')
    o += ['    (0x%08X, %s, 0x%06X),' % (h, rs_str(l), rgb) for h, l, rgb in paints]
    o.append('];\n')
    import re
    names = []
    for src in part_sources:
        names += re.findall(r'weaponmod_[a-z0-9_]+', open(src, encoding='utf-8').read())
    mods = weapon_mods(names)
    o.append('/// `(weapon item hash, weapon part item hash, label)`, sorted by weapon: part items seen in game data')
    o.append('/// (`weaponmod_<gun>_<part>`). The trainer checks each against the item registry before offering it.')
    o.append('pub const WEAPON_MODS: &[(u32, u32, &str)] = &[')
    o += ['    (0x%08X, 0x%08X, %s),' % (w, m, rs_str(l)) for w, m, l in mods]
    o.append('];\n')
    mod_names = vehicle_mod_names(dumps, [v['Name'].lower() for v in vehicles])
    table, blob, seen = [], [], set()
    pos = 0
    for n in mod_names:
        # An item's hash is joaat of its part model's name (rim_highend_021, tyre_lowpro_001: seen in game on
        # the Emerus); some items carry the `vehiclemod_` prefix (NotHGM's confirmed list). Both point here.
        hs = [h for h in (joaat(n), joaat('vehiclemod_' + n)) if h not in seen]
        if not hs:
            continue
        for h in hs:
            seen.add(h)
            table.append((h, pos, len(n)))
        blob.append(n)
        pos += len(n)
    table.sort()
    o.append('/// Vehicle mod model names (DrawableList / FragmentList), back to back; see [`VEHICLE_MOD_INDEX`].')
    o.append('pub const VEHICLE_MOD_NAMES: &str = %s;' % rs_str(''.join(blob)))
    o.append('/// `(joaat(name) or joaat("vehiclemod_" + name), offset, length)` into [`VEHICLE_MOD_NAMES`], sorted by hash.')
    o.append('pub const VEHICLE_MOD_INDEX: &[(u32, u32, u8)] = &[')
    o += ['    (0x%08X, %d, %d),' % (h, p_, l) for h, p_, l in table]
    o.append('];')
    with open(out_path, 'w', encoding='utf-8', newline='\n') as f:
        f.write('\n'.join(o) + '\n')
    print('vehicles %d, game names %d, classes %d, humans %d, paints %d, weapon parts %d, vehicle mod names %d (%d bytes)' % (len(veh), len(game), len(present), len(humans), len(paints), len(mods), len(table), pos))


if __name__ == '__main__':
    main(sys.argv[1], sys.argv[2], sys.argv[3:])
