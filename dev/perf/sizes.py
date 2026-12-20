import os, sys, json, collections
root = sys.argv[1]
def walk(d):
    for dp, dn, fn in os.walk(d):
        for f in fn:
            p = os.path.join(dp, f)
            try: yield p, os.path.getsize(p)
            except OSError: pass
tot = collections.Counter(); cnt = collections.Counter()
ext = collections.Counter(); extc = collections.Counter()
web_parts = collections.Counter(); web_cnt = collections.Counter()
maps = 0; mapc = 0
IMG = {'.png','.jpg','.jpeg','.gif','.webp','.svg','.ico','.avif','.mp4','.webm'}
FONT = {'.woff','.woff2','.ttf','.otf','.eot'}
for p, s in walk(root):
    rel = os.path.relpath(p, root).replace(os.sep,'/')
    top = rel.split('/')[0] if '/' in rel else rel
    tot[top] += s; cnt[top] += 1
    e = os.path.splitext(p)[1].lower()
    if rel.startswith('web/'):
        r = rel[4:]
        if e == '.map': part = 'source maps (*.map)'
        elif e in IMG: part = 'images/media'
        elif e in FONT: part = 'fonts'
        elif r.startswith('.next/static/'): part = '.next/static (client JS/CSS)'
        elif r.startswith('.next/server/'): part = '.next/server (server code + prerendered)'
        elif r.startswith('.next/node_modules/') or r.startswith('node_modules/'): part = 'node_modules'
        elif r.startswith('public/'): part = 'public (other)'
        elif r.startswith('.next/'): part = '.next (other)'
        else: part = 'other'
        web_parts[part] += s; web_cnt[part] += 1
        ext[e] += s; extc[e] += 1
M = 1024*1024
print("TOP-LEVEL")
for k, v in tot.most_common(): print(f"  {k:30s} {v/M:9.1f} MiB {cnt[k]:7d} files")
print(f"  {'TOTAL':30s} {sum(tot.values())/M:9.1f} MiB {sum(cnt.values()):7d} files")
print("WEB PARTS")
for k, v in web_parts.most_common(): print(f"  {k:42s} {v/M:9.1f} MiB {web_cnt[k]:7d}")
print("WEB EXT top")
for k, v in ext.most_common(15): print(f"  {k or '(none)':10s} {v/M:9.1f} MiB {extc[k]:7d}")
