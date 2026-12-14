// 进程级系统设置。
use std::ffi::c_int;

// glibc malloc.h 中的 mallopt 参数。
const M_TRIM_THRESHOLD: c_int = -1;
const M_MMAP_THRESHOLD: c_int = -3;
const M_ARENA_MAX: c_int = -8;

unsafe extern "C" {
    fn mallopt(param: c_int, value: c_int) -> c_int;
}

// 只用一个 arena，并固定 mmap 与 trim 阈值，避免线程 arena 和动态阈值把释放的内存留在进程里。
pub fn tune_malloc() {
    for (param, value) in [
        (M_ARENA_MAX, 1),
        (M_MMAP_THRESHOLD, 64 * 1024),
        (M_TRIM_THRESHOLD, 128 * 1024),
    ] {
        // SAFETY: mallopt 只修改 glibc 分配器参数，参数均为 glibc 定义的有效值。
        let ok = unsafe { mallopt(param, value) };
        assert_eq!(ok, 1, "mallopt({param}, {value}) 失败");
    }
}
