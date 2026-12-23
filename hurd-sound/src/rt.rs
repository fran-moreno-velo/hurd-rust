//===================================================================================//
// rt: puertos privilegiados y prioridad de tiempo real (feature "hurd")             //
//===================================================================================//
//
// En Mach un número de prioridad MENOR es MÁS prioridad; 0 es la máxima.  Subir el
// máximo de un hilo exige el puerto de control del conjunto de procesadores, que se
// obtiene con el puerto host privilegiado (root).  Con el puerto de un hilo de otra
// tarea se le puede cambiar la prioridad igual: así el servidor da tiempo real a sus
// clientes sin que ellos tengan que ser root.

use hurd_sys::gnumach::gnumach_rpc::vm_wire_all;
use hurd_sys::gnumach::vm_wire::{VM_WIRE_CURRENT, VM_WIRE_FUTURE};
use hurd_sys::gnumach::host::{
    get_privileged_ports, host_processor_set_priv, mach_host_self, processor_set_default,
    thread_max_priority, thread_priority,
};
use hurd_sys::gnumach::kern_return::{kern_return_t, KERN_SUCCESS};
use hurd_sys::gnumach::port::{mach_port_t, mach_thread_self, MACH_PORT_NULL};
use hurd_sys::gnumach::task::mach_task_self;
use hurd_rs::gnumach::thread::thread_sched_info;
use hurd_rs::rawtrans::rights;

use std::sync::Arc;

use crate::remote::Demote;
use crate::{Error, Result};

fn kerr(what: &str, kr: kern_return_t) -> Error {
    Error::Backend(format!("{what}: {kr:#x}"))
}

/// Puertos privilegiados (host_priv, maestro de dispositivos).  Solo root.
pub struct Privileged {
    pub host: mach_port_t,
    pub master: mach_port_t,
}

impl Privileged {
    pub fn get() -> Result<Privileged> {
        let (mut host, mut master) = (MACH_PORT_NULL, MACH_PORT_NULL);
        // SAFETY: punteros a variables locales.
        let kr = unsafe { get_privileged_ports(&mut host, &mut master) };
        if kr != KERN_SUCCESS {
            return Err(kerr("get_privileged_ports (¿no eres root?)", kr));
        }
        Ok(Privileged { host, master })
    }
}

impl Drop for Privileged {
    fn drop(&mut self) {
        rights::port_deallocate(self.host);
        rights::port_deallocate(self.master);
    }
}

/// Prioridades (base, actual) del hilo que llama.
pub fn current_priority() -> Result<(i32, i32)> {
    // SAFETY: mach_thread_self devuelve una referencia nueva, que se libera.
    let me = unsafe { mach_thread_self() };
    let r = thread_sched_info(me).map(|i| (i.base_priority, i.cur_priority));
    rights::port_deallocate(me);
    r.map_err(|kr| kerr("thread_info(SCHED)", kr))
}

/// Pone el hilo que llama a la prioridad `pri` (en Mach, menor = más prioridad;
/// 0 es la máxima) y fija en RAM toda la memoria de la tarea, presente y futura,
/// para que un fallo de página no retrase el ciclo de audio.
/// Fija en RAM toda la memoria de la tarea, presente y futura.
pub fn wire_all(p: &Privileged) -> Result<()> {
    // SAFETY: puertos privilegiados válidos; afecta solo a esta tarea.
    let kr = unsafe { vm_wire_all(p.host, mach_task_self(), VM_WIRE_CURRENT | VM_WIRE_FUTURE) };
    if kr != KERN_SUCCESS { return Err(kerr("vm_wire_all", kr)); }
    Ok(())
}

pub fn make_realtime(p: &Privileged, pri: i32) -> Result<()> {
    // SAFETY: mach_thread_self devuelve una referencia nueva, que se libera.
    let me = unsafe { mach_thread_self() };
    let r = set_thread_priority(p, me, pri);
    rights::port_deallocate(me);
    r?;
    // SAFETY: puertos válidos.
    let kr = unsafe { vm_wire_all(p.host, mach_task_self(), VM_WIRE_CURRENT | VM_WIRE_FUTURE) };
    if kr != KERN_SUCCESS { return Err(kerr("vm_wire_all", kr)); }
    Ok(())
}

/// Pone el hilo `thread` (de esta tarea o de otra) a la prioridad `pri`.
pub fn set_thread_priority(p: &Privileged, thread: mach_port_t, pri: i32) -> Result<()> {
    // SAFETY: todas las RPC reciben puertos válidos y punteros a variables locales;
    // las referencias obtenidas se liberan al final.
    unsafe {
        let host = mach_host_self();
        let mut name = MACH_PORT_NULL;
        let kr = processor_set_default(host, &mut name);
        rights::port_deallocate(host);
        if kr != KERN_SUCCESS { return Err(kerr("processor_set_default", kr)); }
        let mut pset = MACH_PORT_NULL;
        let kr = host_processor_set_priv(p.host, name, &mut pset);
        rights::port_deallocate(name);
        if kr != KERN_SUCCESS { return Err(kerr("host_processor_set_priv", kr)); }

        let mut kr = thread_max_priority(thread, pset, pri);
        if kr == KERN_SUCCESS {
            kr = thread_priority(thread, pri, 0);
        }
        rights::port_deallocate(pset);
        if kr != KERN_SUCCESS { return Err(kerr("thread_priority", kr)); }
    }
    Ok(())
}


/// Tiempo real concedido al hilo de un cliente.  Guarda el puerto del hilo y su
/// prioridad original para poder devolvérsela: si el cliente deja de cumplir
/// (Demote) o al cerrarse (Drop).
pub struct RtGuard {
    privileged: Arc<Privileged>,
    thread: mach_port_t,
    normal: i32,
    demoted: bool,
}

impl RtGuard {
    /// Sube `thread` a `pri`.  Toma posesión del send right `thread`.
    pub fn boost(privileged: Arc<Privileged>, thread: mach_port_t, pri: i32) -> Result<RtGuard> {
        let normal = match thread_sched_info(thread) {
            Ok(i) => i.base_priority,
            Err(kr) => {
                rights::port_deallocate(thread);
                return Err(kerr("thread_info(SCHED)", kr));
            }
        };
        if let Err(e) = set_thread_priority(&privileged, thread, pri) {
            rights::port_deallocate(thread);
            return Err(e);
        }
        Ok(RtGuard { privileged, thread, normal, demoted: false })
    }

    /// Prioridad a la que vuelve el hilo.
    pub fn normal_priority(&self) -> i32 { self.normal }
}

impl Demote for RtGuard {
    fn demote(&mut self) -> Option<bool> {
        if self.demoted { return None; }
        self.demoted = true;
        Some(set_thread_priority(&self.privileged, self.thread, self.normal).is_ok())
    }
}

impl Drop for RtGuard {
    fn drop(&mut self) {
        self.demote();
        rights::port_deallocate(self.thread);
    }
}
