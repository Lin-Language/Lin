import re,sys,collections
g=collections.Counter(); lin=collections.Counter(); rt=collections.defaultdict(collections.Counter)
for l in open(sys.argv[1]):
    m=re.match(r'\s*([\d,]+) \([^)]*\)\s+(.*)',l)
    n=int(m.group(1).replace(',','')); f=m.group(2)
    if 'PROGRAM TOTALS' in f: total=n; continue
    f=f.replace('???:','')
    if f.startswith('______') or f.startswith('__cls') or f.startswith('__') and 'fusion' not in f or f in('count','run','planAll'):
        short=re.sub(r"^_+(cls[a-z_0-9]*?_+)?(typedu_\d+_+)?","",f)
        short=re.sub(r"(lin_modules_gtfs_lin_)?src_","",short); short=re.sub(r"_h[0-9a-f]{16}_"," ",short)
        lin[re.sub(r"'\d+$","",short)]+=n; g['Lin code']+=n; continue
    if re.search(r'^mi_|_mi_',f): k='allocator (mimalloc)'
    elif re.search(r'release|_drop|free_box|drop_value',f): k='release/drop'
    elif 'retain' in f: k='retain'
    elif re.search(r'lin_array_alloc|lin_array_push|append_tagged|list_copy|spread|list_range|slice|memmove|memcpy|array_reserve|reverse|flat_map|sealed_ptr_array',f): k='array build/copy'
    elif re.search(r'stamp|shape|sip|Sip|hash_one|RandomState|hashbrown',f): k='shape stamping'
    elif re.search(r'box_|array_get|borrow_value|unbox|cell_alloc|lin_alloc|obj_alloc',f): k='boxing, element reads, small allocs'
    elif 'map_' in f: k='map lookups'
    else: k='other'
    g[k]+=n; rt[k][re.sub(r"'\d+$","",f.split('::')[-1])[:40]]+=n
print(f'total {total/1e6:.0f}M')
for k,v in g.most_common(): print(f'{v/1e6:6.0f}M {100*v/total:5.1f}% {k}: ' + ', '.join(f'{a} {b/1e6:.0f}' for a,b in rt[k].most_common(5)))
print('-- Lin functions (self)')
for k,v in lin.most_common(14): print(f'{v/1e6:6.0f}M {100*v/total:5.1f}% {k[:110]}')
