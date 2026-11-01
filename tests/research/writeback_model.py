#!/usr/bin/env python3
"""Bounded S3-04 state experiments, not an implementation or SMP/hardware proof."""
from pathlib import Path
from dataclasses import dataclass, field, asdict
from itertools import permutations
import datetime
import hashlib
import json
root=Path(__file__).resolve().parents[2]
out=root/'tests/results'/datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-writeback-model')
out.mkdir(parents=True)
@dataclass
class Page:
    value:int=0
    disk:int=0
    generation:int=0
    dirty:bool=False
    writable:list=field(default_factory=lambda:[False,False])
    trace:list=field(default_factory=list)
    def event(self,name):self.trace.append({'event':name,'value':self.value,'disk':self.disk,'generation':self.generation,'dirty':self.dirty,'writable':self.writable.copy()})
    def write(self,alias=0,buffered=False):
        if buffered or not self.writable[alias]:
            self.generation+=1;self.dirty=True;self.writable[alias]=True
        self.value+=1;self.event('buffered-write' if buffered else 'mapped-write-'+str(alias))
    def begin(self):
        # Assumption: all aliases revoked + all TLB acknowledgments and kernel-writer
        # serialization complete BEFORE the snapshot; this is not proved here.
        self.writable=[False]*len(self.writable)
        token=(self.generation,self.value);self.event('freeze-all-aliases-and-snapshot');return token
    def complete(self,token,ok=True):
        if ok:
            self.disk=token[1]
            self.dirty=self.generation!=token[0]
        self.event('full-io-complete' if ok else 'io-error-retain-dirty')
    def sync(self):
        if self.dirty:self.complete(self.begin())
checks=[]
def result(name,kind,detail,trace=None):checks.append({'name':name,'kind':kind,'status':'PASS','detail':detail,'trace':trace or []})
# Original failure: a readable mapping is already writable and does not notify Page.
p=Page(writable=[True,True]);p.write();assert not p.dirty and p.disk!=p.value
result('original-read-first','expected_counterexample','Writable read mapping bypasses software dirty; skipping clean pages loses the write',p.trace)
p.disk=p.value;assert p.disk==p.value
result('A-conservative-copy','bounded_positive','Unconditional current-page writeback covers this omitted event; it does not prove concurrent snapshot safety')
# A one-time write fault is insufficient if a successful sync clears dirty but leaves W.
p=Page();p.write();p.disk=p.value;p.dirty=False;p.write();assert not p.dirty and p.disk!=p.value
result('naive-fault-once','expected_counterexample','After first sync, a still-writable alias changes without a second dirty event',p.trace)
# Correct abstract epoch/rearm protocol under its explicit atomic-snapshot assumptions.
for order in permutations(['second-write','complete-first-io']):
 p=Page();p.write();token=p.begin()
 for event in order:
  if event=='second-write':p.write(alias=1)
  else:p.complete(token)
 assert p.dirty;p.sync();assert p.disk==p.value and not p.dirty
 result('B-redirty-order-'+str(len(checks)),'bounded_positive',list(order),p.trace)
# The boolean-only completion loses an update that happened during I/O.
p=Page();p.write();token=p.begin();p.write(alias=1);p.disk=token[1];p.dirty=False
assert p.disk!=p.value and not p.dirty
result('naive-clear-after-io','expected_counterexample','Completing old I/O must not clear a newer write generation',p.trace)
for failure in ['io-error','short-write','device-flush-error']:
 p=Page();p.write();token=p.begin();p.complete(token,ok=False);assert p.dirty;p.sync();assert p.disk==p.value
 result('B-retain-'+failure,'bounded_positive','Abstract failure must retain retryable dirty state and propagate an error',p.trace)
# Missing another virtual alias makes a single-PTE collector unsound.
pte_dirty=[False,True];value=1;disk=0
assert not pte_dirty[0] and disk!=value
result('C-one-alias-only','expected_counterexample','Scanning one address space cannot observe another alias dirtying the same file page')
if any(pte_dirty):disk=value
assert disk==value
result('C-all-alias-union','bounded_positive','OR across all live aliases detects this event; hardware clearing and lifecycle races are not modeled')
# EOF is independent of the detector; all three designs must clip the last page.
for size in [0,1,4095,4096,4097,8197]:
 counts=[min(4096,max(0,size-offset)) for offset in range(0,12288,4096)]
 assert sum(counts)==size
result('EOF-clipping','bounded_positive','Last-page writeback uses logical length rather than extending an 8197-byte file to 12288 bytes')
# A model work count, emphatically not a timing or throughput result.
result('selectivity-work-count','analytical_only',{'cached_pages':1024,'dirty_pages':1,'A_pages_considered_for_write':1024,'selective_pages':1,'not_a_speedup_measurement':True})
sources={}
for name in ['os/src/fs/ext4/inode.rs','os/src/mm/vm/uvm.rs','hal/src/component/pagetable/riscv64.rs','hal/src/component/pagetable/loongarch64.rs','hal/src/component/trap/loongarch64/mod.rs']:
 sources[name]=hashlib.sha256((root/name).read_bytes()).hexdigest()
report={'status':'PASS','task':'S3-04','actual_date':'2026-10-28','scope':'BOUNDED_ABSTRACT_STATE_MODEL_ONLY','checks':checks,'check_count':len(checks),'source_fingerprints':sources,'model_sha256':hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),'assumptions':['Writes are modeled as atomic value+notification events','B snapshot is stable only after all writable aliases/TLBs and kernel writers are synchronized','Only one-page epochs; no real permission, TLB, memory-ordering, inode lifetime or truncate race is executed'],'not_proven':['Kernel implementation correctness','SMP correctness','Hardware dirty collection/clearing','Actual selective-write performance','Snapshot stability or deadlock freedom']}
(out/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
(out/'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；仅需 Python 3，无需 QEMU。

```bash
cd {root}
python3 tests/research/writeback_model.py
```

预期 PASS: bounded writeback model / 退出 0；断言失败非零。result.json 包含轨迹、假设、源码指纹和未证明项。
expected_counterexample 的 PASS 表示预期找到了反例，不代表那个错误方案通过。模型的原子快照/全部别名重保护是假设，不能冒充实际硬件或多核证明。
''')
print(f'PASS: bounded writeback model ({len(checks)} checks); {out.relative_to(root)}')
