//! The network block: Windows Filtering Platform filters that refuse the offline sandbox account
//! every connection out, every packet, every listening socket and every connection in, for every
//! protocol, loopback included.
//!
//! **Never filter the layers where a port is taken** (`ALE_RESOURCE_ASSIGNMENT`) by the account
//! alone: see docs/NATIVE-WINDOWS-SANDBOX.md, "The frozen PC". Taking a port stays allowed here;
//! nothing can be sent or received through it.
//!
//! The way the filters are made and scoped to an account follows OpenAI Codex's
//! `windows-sandbox-rs/src/wfp.rs` at 8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e (Apache-2.0),
//! changed: our own keys, per Windows user; one block per layer with no condition but the account,
//! where Codex blocks chosen ports here and the rest in Windows Firewall.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    FWP_E_FILTER_NOT_FOUND, FWP_E_NOT_FOUND, FWP_E_PROVIDER_NOT_FOUND, FWP_E_SUBLAYER_NOT_FOUND, HANDLE,
};
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::*;
use windows_sys::core::GUID;

use super::sys::{Descriptor, Res, code, wide};

const RPC_C_AUTHN_DEFAULT: u32 = 0xFFFF_FFFF;

/// The layers where a socket listens, connects (or sends its first packet) or is connected to.
const LAYERS: [(&str, GUID); 6] = [
    ("listen v4", FWPM_LAYER_ALE_AUTH_LISTEN_V4),
    ("listen v6", FWPM_LAYER_ALE_AUTH_LISTEN_V6),
    ("connect v4", FWPM_LAYER_ALE_AUTH_CONNECT_V4),
    ("connect v6", FWPM_LAYER_ALE_AUTH_CONNECT_V6),
    ("accept v4", FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4),
    ("accept v6", FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6),
];

struct Engine(HANDLE);

impl Engine {
    fn open() -> Res<Engine> {
        let mut h: HANDLE = null_mut();
        // SAFETY: a local, unauthenticated-identity session with the defaults.
        ok("The network filters cannot be opened", unsafe {
            FwpmEngineOpen0(null(), RPC_C_AUTHN_DEFAULT, null(), null(), &mut h)
        })?;
        Ok(Engine(h))
    }

    /// `work` in one transaction: all of it, or none.
    fn transaction(&self, work: impl FnOnce() -> Res<()>) -> Res<()> {
        // SAFETY: this engine's own handle, here and below.
        ok("The network filters cannot be changed", unsafe { FwpmTransactionBegin0(self.0, 0) })?;
        let done = work().and_then(|()| {
            // SAFETY: as above.
            ok("The network filters cannot be saved", unsafe { FwpmTransactionCommit0(self.0) })
        });
        if done.is_err() {
            // SAFETY: as above; a transaction that did not commit is dropped.
            unsafe { FwpmTransactionAbort0(self.0) };
        }
        done
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: closed once.
        unsafe { FwpmEngineClose0(self.0) };
    }
}

fn ok(what: &str, r: u32) -> Res<()> {
    if r == 0 { Ok(()) } else { Err(code(what, r)) }
}

/// Deleting what is not there is fine.
fn gone(what: &str, r: u32) -> Res<()> {
    let absent = [FWP_E_FILTER_NOT_FOUND, FWP_E_SUBLAYER_NOT_FOUND, FWP_E_PROVIDER_NOT_FOUND, FWP_E_NOT_FOUND];
    if absent.iter().any(|a| *a as u32 == r) { Ok(()) } else { ok(what, r) }
}

/// A key of our own for one object of one sandbox: the same each time, shared with nothing else.
fn key(id: &str, name: &str) -> GUID {
    let d = ring::digest::digest(&ring::digest::SHA256, format!("claude-switch sandbox wfp {id} {name}").as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&d.as_ref()[..16]);
    GUID::from_u128(u128::from_be_bytes(b))
}

fn blob() -> FWP_BYTE_BLOB {
    FWP_BYTE_BLOB { size: 0, data: null_mut() }
}

/// Blocks every socket of the account with SID `sid`. Replaces an earlier block of this sandbox.
pub fn install(id: &str, sid: &str) -> Res<()> {
    super::guard::allowed()?;
    let engine = Engine::open()?;
    // A filter's user condition is a security descriptor that grants "match" to the account.
    let who = Descriptor::parse(&format!("O:LSD:(A;;CC;;;{sid})"))?;
    // SAFETY: a valid descriptor.
    let len = unsafe { windows_sys::Win32::Security::GetSecurityDescriptorLength(who.ptr()) };
    let mut matches = FWP_BYTE_BLOB { size: len, data: who.ptr().cast::<u8>() };
    let (provider_key, sublayer_key) = (key(id, "provider"), key(id, "sublayer"));
    let mut name = wide(format!("Claude Switch sandbox {id}"));
    let mut about = wide("No network for commands in Claude Switch's sandbox");
    let mut shown = || FWPM_DISPLAY_DATA0 { name: name.as_mut_ptr(), description: about.as_mut_ptr() };
    engine.transaction(|| {
        delete_all(&engine, id)?;
        let provider = FWPM_PROVIDER0 {
            providerKey: provider_key,
            displayData: shown(),
            flags: FWPM_PROVIDER_FLAG_PERSISTENT,
            providerData: blob(),
            serviceName: null_mut(),
        };
        // SAFETY: every pointer in the structures outlives the calls, here and below.
        ok("The network filters' owner cannot be added", unsafe { FwpmProviderAdd0(engine.0, &provider, null_mut()) })?;
        let sublayer = FWPM_SUBLAYER0 {
            subLayerKey: sublayer_key,
            displayData: shown(),
            flags: FWPM_SUBLAYER_FLAG_PERSISTENT,
            providerKey: std::ptr::from_ref(&provider_key).cast_mut(),
            providerData: blob(),
            weight: 0xFFFF,
        };
        // SAFETY: as above.
        ok("The network filters' layer cannot be added", unsafe { FwpmSubLayerAdd0(engine.0, &sublayer, null_mut()) })?;
        for (name, layer) in LAYERS {
            let mut condition = FWPM_FILTER_CONDITION0 {
                fieldKey: FWPM_CONDITION_ALE_USER_ID,
                matchType: FWP_MATCH_EQUAL,
                conditionValue: FWP_CONDITION_VALUE0 {
                    r#type: FWP_SECURITY_DESCRIPTOR_TYPE,
                    Anonymous: FWP_CONDITION_VALUE0_0 { sd: &mut matches },
                },
            };
            // SAFETY: an all-zero filter is a valid empty one; the fields that matter are set below.
            let mut filter: FWPM_FILTER0 = unsafe { std::mem::zeroed() };
            filter.filterKey = key(id, name);
            filter.displayData = shown();
            // Persistent, and not to be overruled by another program's permit.
            filter.flags = FWPM_FILTER_FLAG_PERSISTENT | FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT;
            // No provider: a filter whose provider names no service is kept, but one with none at
            // all is always in force from the start of the filtering engine.
            filter.layerKey = layer;
            filter.subLayerKey = sublayer_key;
            filter.numFilterConditions = 1;
            filter.filterCondition = &mut condition;
            filter.action.r#type = FWP_ACTION_BLOCK;
            // SAFETY: as above.
            ok(&format!("The network filter \"{name}\" cannot be added"), unsafe {
                FwpmFilterAdd0(engine.0, &filter, null_mut(), null_mut())
            })?;
        }
        Ok(())
    })
}

fn delete_all(engine: &Engine, id: &str) -> Res<()> {
    // Also remove the first prototype's bind filters. Never install them.
    for name in LAYERS.map(|(name, _)| name).into_iter().chain(["bind v4", "bind v6"]) {
        // SAFETY: an open engine and a key, here and below.
        gone("A network filter cannot be removed", unsafe { FwpmFilterDeleteByKey0(engine.0, &key(id, name)) })?;
    }
    // SAFETY: as above.
    gone("The network filters' layer cannot be removed", unsafe {
        FwpmSubLayerDeleteByKey0(engine.0, &key(id, "sublayer"))
    })?;
    // SAFETY: as above.
    gone("The network filters' owner cannot be removed", unsafe {
        FwpmProviderDeleteByKey0(engine.0, &key(id, "provider"))
    })
}

pub fn remove(id: &str) -> Res<()> {
    super::guard::allowed()?;
    let engine = Engine::open()?;
    engine.transaction(|| delete_all(&engine, id))
}

/// A successful send is inconclusive for UDP. Require an actual drop recorded by our
/// connect filter for this probe. Never switch on system-wide logging to get one.
pub fn confirm_udp(id: &str, port: u16, since: std::time::SystemTime) -> Res<()> {
    let engine = Engine::open()?;
    let mut filter = null_mut();
    // SAFETY: the engine owns the returned allocation until we free it below.
    let filter_id = unsafe {
        ok("Cannot identify the network block", FwpmFilterGetByKey0(engine.0, &key(id, "connect v4"), &mut filter))?;
        let number = (*filter).filterId;
        FwpmFreeMemory0(std::ptr::addr_of_mut!(filter).cast());
        number
    };
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if dropped(&engine, filter_id, port, since)? {
            return Ok(());
        }
    }
    Err("Windows did not record the sandbox filter blocking the UDP check".into())
}

fn filetime(time: std::time::SystemTime) -> Res<windows_sys::Win32::Foundation::FILETIME> {
    let elapsed = time.duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?;
    let ticks = elapsed.as_nanos() / 100 + 116_444_736_000_000_000;
    Ok(windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 })
}

fn dropped(engine: &Engine, filter: u64, port: u16, since: std::time::SystemTime) -> Res<bool> {
    let mut condition = FWPM_FILTER_CONDITION0 {
        fieldKey: FWPM_CONDITION_IP_REMOTE_PORT,
        matchType: FWP_MATCH_EQUAL,
        conditionValue: FWP_CONDITION_VALUE0 { r#type: FWP_UINT16, Anonymous: FWP_CONDITION_VALUE0_0 { uint16: port } },
    };
    let template = FWPM_NET_EVENT_ENUM_TEMPLATE0 {
        startTime: filetime(since)?,
        endTime: filetime(std::time::SystemTime::now())?,
        numFilterConditions: 1,
        filterCondition: &mut condition,
    };
    let mut handle = null_mut();
    let mut entries = null_mut();
    let mut count = 0;
    // SAFETY: the template and its condition live through the call. Only read the
    // union of a classify-drop event. The entries share one allocation.
    unsafe {
        ok(
            "The UDP check cannot read network events",
            FwpmNetEventCreateEnumHandle0(engine.0, &template, &mut handle),
        )?;
        let result = FwpmNetEventEnum1(engine.0, handle, 32, &mut entries, &mut count);
        FwpmNetEventDestroyEnumHandle0(engine.0, handle);
        ok("The UDP check cannot read network drops", result)?;
        let found = (0..count as usize).any(|i| {
            let event = &**entries.add(i);
            let h = &event.header;
            let need = FWPM_NET_EVENT_FLAG_IP_PROTOCOL_SET
                | FWPM_NET_EVENT_FLAG_LOCAL_PORT_SET
                | FWPM_NET_EVENT_FLAG_REMOTE_PORT_SET;
            if event.r#type != FWPM_NET_EVENT_TYPE_CLASSIFY_DROP
                || h.flags & need != need
                || h.ipProtocol != 17
                || h.remotePort != port
                || h.localPort != super::probe::source(port)
            {
                return false;
            }
            event.Anonymous.classifyDrop.as_ref().is_some_and(|d| d.isLoopback != 0 && d.filterId == filter)
        });
        if !entries.is_null() {
            FwpmFreeMemory0(std::ptr::addr_of_mut!(entries).cast());
        }
        Ok(found)
    }
}
