//! 播放提交的串行化入口：解析播放地址在锁外完成，播放提交与前台操作共用同一把锁。
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static COMMIT: Mutex<()> = Mutex::new(());
static GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn lock() -> Result<MutexGuard<'static, ()>, String> {
    COMMIT.lock().map_err(|_| "播放状态锁异常".to_string())
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

pub fn invalidate() -> u64 {
    GENERATION.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
}
