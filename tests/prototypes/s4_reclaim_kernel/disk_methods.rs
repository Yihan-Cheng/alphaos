    pub fn reserve_recovery(&mut self)->Result<(),i32>{
        if self.recovery.is_some(){return Err(16);}
        if self.dev.s4_info()[7]==0{return Err(95);}
        self.recovery=Some(self.dev.s4_reserve(crate::s4_block_pool::Class::Recovery).map_err(|e|e as i32)?);Ok(())
    }
    pub fn release_recovery(&mut self)->Result<(),i32>{
        let t=self.recovery.ok_or(22)?;
        if self.dev.s4_pending(t).map_err(|e|e as i32)?{return Err(16);}
        self.dev.s4_cancel(t).map_err(|e|e as i32)?;self.recovery=None;Ok(())
    }
    pub fn has_recovery(&self)->bool{self.recovery.is_some()}
    fn reserved_io(&mut self,op:crate::s4_block_pool::Op,id:usize,read:&mut [u8],write:&[u8])->Result<(),i32>{
        let t=self.recovery.ok_or(22)?;
        let len=if op==crate::s4_block_pool::Op::Read{read.len()}else if op==crate::s4_block_pool::Op::Write{write.len()}else{0};
        crate::s4_pool_probe::device_begin();
        let result=(||{
            self.dev.s4_submit(t,op,id,write,len).map_err(|e|e as i32)?;
            for _ in 0..2_000_000{
                self.dev.s4_poll().map_err(|e|e as i32)?;
                if !self.dev.s4_pending(t).map_err(|e|e as i32)?{
                    return self.dev.s4_finish(t,read).map_err(|e|e as i32);
                }
                core::hint::spin_loop();
            }
            Err(11) // The held slot remains owned; timeout does not assert DMA stopped.
        })();
        crate::s4_pool_probe::device_end();result
    }
    pub fn recovery_barrier(&mut self)->Result<(),i32>{self.reserved_io(crate::s4_block_pool::Op::Flush,0,&mut [],&[])}
    fn backend_read(&mut self,id:usize,buf:&mut [u8])->Result<(),i32>{
        if self.recovery.is_some(){self.reserved_io(crate::s4_block_pool::Op::Read,id,buf,&[])}else{let result=self.dev.bounded_read(id,buf);if let Err(e)=result{hal::println!("S4_RECLAIM_DISK_ERROR id={} bytes={} size={} error={:?}",id,buf.len(),self.dev.size(),e);}result.map_err(|e|e as i32)}
    }
    fn backend_write(&mut self,id:usize,buf:&[u8])->Result<(),i32>{
        if self.recovery.is_some(){self.reserved_io(crate::s4_block_pool::Op::Write,id,&mut [],buf)}else{self.dev.bounded_write(id,buf).map_err(|e|e as i32)}
    }
