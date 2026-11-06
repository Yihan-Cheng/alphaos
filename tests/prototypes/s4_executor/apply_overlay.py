"""Install dispatch probe into a private source export only."""
from pathlib import Path
import shutil
import difflib

def apply(sandbox, proto, patch):
    sandbox, proto=Path(sandbox),Path(proto)
    changes=[]
    tracked=['os/src/main.rs','os/src/executor/mod.rs','os/src/trap/mod.rs','os/src/mm/allocator/heap_allocator.rs']
    originals={n:(sandbox/n).read_text() for n in tracked}
    def edit(name, old, new, count=1):
        p=sandbox/name;s=p.read_text()
        if s.count(old)!=count:raise RuntimeError(f'{name}: anchor count != {count}: {old[:60]}')
        n=s.replace(old,new);p.write_text(n)
        changes.extend(difflib.unified_diff(s.splitlines(True),n.splitlines(True),fromfile='a/'+name,tofile='b/'+name))
    shutil.copy2(proto/'kernel_probe.rs',sandbox/'os/src/s4_executor.rs')
    for src,dest in [('recovery.rs','s4_recovery_core.rs'),('dispatch.rs','s4_reserved_wake.rs')]:
        shutil.copy2(proto.parent/'s4_runtime'/src,sandbox/'os/src'/dest)
    edit('os/src/main.rs','mod executor;','mod executor;\nmod s4_executor;')
    edit('os/src/main.rs','        executor::init();','        executor::init();\n        s4_executor::install();')
    edit('os/src/executor/mod.rs','    let mut len = 0;','    let mut len = 0;\n    crate::s4_executor::dispatch(!TASK_QUEUE.is_empty());')
    edit('os/src/executor/mod.rs','        runnable.run();','        runnable.run();\n        crate::s4_executor::dispatch(!TASK_QUEUE.is_empty());',count=2)
    # Both user and kernel timer trap paths publish the fixed hint. No root mutation in IRQ.
    edit('os/src/trap/mod.rs','            IRQ_COUNTER.lock().add_timer_irq_cnt();',
         '            crate::s4_executor::timer_tick();\n            IRQ_COUNTER.lock().add_timer_irq_cnt();',count=2)
    edit('os/src/mm/allocator/heap_allocator.rs','        HEAP_INSTANCE\n            .lock()',
         '        crate::s4_executor::note_allocation();\n        HEAP_INSTANCE\n            .lock()',count=2)
    # One original-to-final patch, including the installed modules, for review/reapply.
    for n in ['os/src/s4_executor.rs','os/src/s4_recovery_core.rs','os/src/s4_reserved_wake.rs']:
        originals[n]=''
    changes=[]
    for n,old in originals.items():
        changes.extend(difflib.unified_diff(old.splitlines(True),(sandbox/n).read_text().splitlines(True),
            fromfile='a/'+n if old else '/dev/null',tofile='b/'+n))
    patch.write_text(''.join(changes))
