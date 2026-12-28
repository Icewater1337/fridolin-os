import re,sys,collections
def names(p):
    c=collections.Counter(); e=collections.Counter()
    for l in open(p,errors="replace"):
        m=re.match(r'^(?:\d+\s+)?([a-z_0-9]+)\(',l)
        if m: c[m[1]]+=1
        m2=re.match(r'^(?:\d+\s+)?<\.\.\. ([a-z_0-9]+) resumed',l)
    return c
for p in sys.argv[1:]:
    c=names(p); print(p.split('/')[-1],len(c),'distinct',sum(c.values()),'calls'); print('  '+' '.join(f'{k}:{v}' for k,v in c.most_common()))
