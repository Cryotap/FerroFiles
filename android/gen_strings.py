import re, os, collections
BASE = os.path.dirname(os.path.abspath(__file__))
S=os.path.join(os.path.dirname(os.path.abspath(__file__)),'i18n.txt')
LANGS='es fr de pt it ru tr ar hi ja ko zh'.split()
rows=[l.rstrip('\n').split('\t') for l in open(S, encoding='utf-8') if l.strip()]
def slug(t): return re.sub(r'[^a-z0-9]+','_',t.lower()).strip('_')
def specs(t): return sorted(re.findall(r'%(?:\d\$)?[sd]',t) and [m[-1] for m in re.findall(r'%(?:\d+\$)?([sd])',t)])
seen=collections.defaultdict(list)
for en,tr in rows:
    seen[slug(en)].append(en)
    parts=tr.split('|')
    assert len(parts)==12,(en,len(parts))
    for lang,p in zip(LANGS,parts):
        assert specs(p)==specs(en),(en,lang,p)
dups={k:v for k,v in seen.items() if len(v)>1}
assert not dups,dups
def esc(t):
    return t.replace('&','&amp;').replace('<','&lt;').replace("'","\\'").replace('"','\\"')
def positional(t):
    n=len(re.findall(r'%[sd]',t))
    if n<2 or '$' in t: return t
    i=0
    def r(m):
        nonlocal i; i+=1; return f'%{i}${m.group(1)}'
    return re.sub(r'%([sd])',r,t)
def write(folder,items):
    os.makedirs(folder,exist_ok=True)
    with open(folder+'/strings.xml','w',encoding='utf-8') as f:
        f.write('<?xml version="1.0" encoding="utf-8"?>\n<resources>\n')
        for en,t in items: f.write(f'    <string name="s_{slug(en)}">{esc(t)}</string>\n')
        f.write('</resources>\n')
write(BASE + "/app/src/main/res/values",[(en,positional(en)) for en,_ in rows])
for i,lang in enumerate(LANGS):
    write(f'{BASE}/app/src/main/res/values-{lang}',[(en,tr.split('|')[i]) for en,tr in rows])
print(len(rows),'strings,',len(LANGS),'languages')
