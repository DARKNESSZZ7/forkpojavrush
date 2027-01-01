#!/usr/bin/env python3
"""Makes crates/app/data/lucide/icons.json, the icon library people pick an account's icon from,
from a lucide-static release (its icon-nodes.json and tags.json):

    python3 tools/lucide_icons.py <lucide-static folder>

Each entry is [name, tags, path]: the path is the icon's SVG elements as one SVG path string on
the 24 px grid (circles, ellipses, rects, lines and polylines turned into path data), as
Icons.qml holds the kit's icons."""
import json
import os
import re
import sys


def num(x):
    return '%g' % float(x)


def number_end(s, i):
    """The end of the SVG number at or after `i` (separators skipped), or None."""
    while i < len(s) and s[i] in ' ,':
        i += 1
    start = i
    if i < len(s) and s[i] in '-+':
        i += 1
    dot = False
    while i < len(s) and (s[i].isdigit() or (s[i] == '.' and not dot)):
        dot |= s[i] == '.'
        i += 1
    return i if any(c.isdigit() for c in s[start:i]) else None


def standalone(path):
    """A path that is safe to join with others, as hyperbox-tokens' icons.rs makes the kit's: a
    leading relative `m9 13 3 3` becomes `M9 13 l3 3`."""
    if not path.startswith('m'):
        return path
    rest = path[1:]
    first = number_end(rest, 0)
    end = number_end(rest, first) if first is not None else None
    if end is None:
        return 'M' + rest
    pair, tail = rest[:end], rest[end:]
    if tail.lstrip()[:1] and (tail.lstrip()[0].isdigit() or tail.lstrip()[0] in '-+.'):
        return 'M%s l%s' % (pair, tail.lstrip())
    return 'M' + pair + tail


def element(tag, a):
    if tag == 'path':
        return standalone(a['d'].strip())
    if tag == 'line':
        return 'M%s %sL%s %s' % (num(a['x1']), num(a['y1']), num(a['x2']), num(a['y2']))
    if tag in ('polyline', 'polygon'):
        n = re.findall(r'-?[\d.]+', a['points'])
        pts = ['%s %s' % (n[i], n[i + 1]) for i in range(0, len(n), 2)]
        return 'M' + ' L'.join(pts) + ('z' if tag == 'polygon' else '')
    if tag in ('circle', 'ellipse'):
        cx, cy = float(a['cx']), float(a['cy'])
        rx = float(a.get('r', a.get('rx')))
        ry = float(a.get('r', a.get('ry')))
        return 'M%s %sa%s %s 0 1 0 %s 0a%s %s 0 1 0 %s 0' % (
            num(cx - rx), num(cy), num(rx), num(ry), num(2 * rx), num(rx), num(ry), num(-2 * rx))
    if tag == 'rect':
        x, y, w, h = (float(a.get(k, 0)) for k in ('x', 'y', 'width', 'height'))
        r = float(a.get('rx', a.get('ry', 0)))
        if not r:
            return 'M%s %sh%sv%sh%sz' % (num(x), num(y), num(w), num(h), num(-w))
        return ('M%s %sh%sa%s %s 0 0 1 %s %sv%sa%s %s 0 0 1 %s %sh%sa%s %s 0 0 1 %s %sv%sa%s %s 0 0 1 %s %sz' % (
            num(x + r), num(y), num(w - 2 * r), num(r), num(r), num(r), num(r), num(h - 2 * r),
            num(r), num(r), num(-r), num(r), num(-(w - 2 * r)), num(r), num(r), num(-r), num(-r),
            num(-(h - 2 * r)), num(r), num(r), num(r), num(-r)))
    raise ValueError('unknown element ' + tag)


def main(folder):
    nodes = json.load(open(os.path.join(folder, 'icon-nodes.json')))
    tags = json.load(open(os.path.join(folder, 'tags.json')))
    out = []
    for name in sorted(nodes):
        path = ' '.join(element(tag, attrs) for tag, attrs in nodes[name])
        out.append([name, ' '.join(tags.get(name, [])), path])
    target = os.path.join(os.path.dirname(__file__), '..', 'crates', 'app', 'data', 'lucide', 'icons.json')
    with open(target, 'w') as f:
        f.write('[\n' + ',\n'.join(json.dumps(e, ensure_ascii=False, separators=(',', ':')) for e in out) + '\n]\n')
    print(len(out), 'icons')


if __name__ == '__main__':
    main(sys.argv[1])
