//===========================================================================//
// hurd_sys::gnumach::vm_cache_statistics                                    //
//---------------------------------------------------------------------------//
// From gnumach                                                              //
// include/mach/vm_cache_statistics.h                                        //
//===========================================================================//

use crate::gnumach::vm_types::integer_t;

/// struct[11] of integer_t en gnumach.defs (RPC vm_cache_statistics).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct vm_cache_statistics {
    pub cache_object_count: integer_t,  // # of cached objects
    pub cache_count: integer_t,         // # of cached pages
    pub active_tmp_count: integer_t,    // # of active temporary pages
    pub inactive_tmp_count: integer_t,  // # of inactive temporary pages
    pub active_perm_count: integer_t,   // # of active permanent pages
    pub inactive_perm_count: integer_t, // # of inactive permanent pages
    pub dirty_count: integer_t,         // # of dirty pages
    pub laundry_count: integer_t,       // # of pages being laundered
    pub writeback_count: integer_t,     // # of pages being written back
    pub slab_count: integer_t,          // # of slab allocator pages
    pub slab_reclaim_count: integer_t,  // # of reclaimable slab pages
}
pub type vm_cache_statistics_t = *mut vm_cache_statistics;
pub type vm_cache_statistics_data_t = vm_cache_statistics;
const _: () = assert!(std::mem::size_of::<vm_cache_statistics>() == 11 * 4);
