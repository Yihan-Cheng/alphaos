    fn commit_metadata(&self,test:usize)->Result<(),crate::syscall::SysError>{
        use core::sync::atomic::{AtomicUsize,Ordering::SeqCst};
        use crate::syscall::SysError;
        extern "C" {fn alpha_mount_commit(name:*const core::ffi::c_char,inject:i32)->i32;
            fn alpha_mount_observe(name:*const core::ffi::c_char,mem:*mut u32,disk:*mut u32)->i32;}
        static INJECTED:AtomicUsize=AtomicUsize::new(0);
        if self.committing.swap(true,SeqCst){return Err(SysError::EAGAIN);}
        // Admission token, not a spinning/IRQ-disabling lock. No lock guards across I/O.
        self.pending.store(true,SeqCst);
        let inject=test!=0 && INJECTED.fetch_or(1<<test,SeqCst)&(1<<test)==0;
        let result=(||{
            let mut mem=0;let mut disk=0;
            let e=unsafe{alpha_mount_observe(self.mount.as_ptr(),&mut mem,&mut disk)};
            if e!=0{return Err(SysError::EIO);}
            hal::println!("S4_COMMIT_BEFORE mount={} mem={} disk={} test={}",self.mount.to_str().unwrap(),mem,disk,test);
            let e=unsafe{alpha_mount_commit(self.mount.as_ptr(),(inject&&test==1)as i32)};
            if e!=0{return Err(SysError::from_repr(e).unwrap_or(SysError::EIO));}
            self.inner.device.as_ref().ok_or(SysError::EIO)?.flush()?;
            // A test-only uncertain result AFTER the actual barrier completion.
            if inject&&test==2{return Err(SysError::EIO);}
            let e=unsafe{alpha_mount_observe(self.mount.as_ptr(),&mut mem,&mut disk)};
            if e!=0||mem!=disk{return Err(SysError::EIO);}
            hal::println!("S4_COMMIT_AFTER mem={} disk={} barrier=ok test={}",mem,disk,test);
            Ok(())
        })();
        // Conservative always-due policy: never clear new metadata modifications.
        // pending denotes a required future rescan, not an exact dirty bitmap.
        self.committing.store(false,SeqCst);
        hal::println!("S4_COMMIT_RESULT result={:?} retained_rescan={}",result,self.pending.load(SeqCst));
        result
    }
