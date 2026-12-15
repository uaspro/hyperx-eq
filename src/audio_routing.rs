//! Read-only check of Windows sound routing for the Game/Chat balance.
//!
//! Windows lists the headset as two playback devices, Game and Chat. The balance only reaches
//! voice chat when Windows plays sound on Game (the default device) and voice apps use Chat (the
//! default communication device). This reads both defaults through Core Audio and says whether
//! that holds. It never changes them: Windows has no documented way to, so the user picks the
//! devices in Sound settings.
//!
//! The window asks only while its Headset page is open. All COM calls are in [`com`].

use windows_sys::core::HRESULT;

/// Text both headset devices carry in their adapter name, which Windows shows in parentheses after
/// the device name: "HyperX Cloud Alpha 2 Wireless Game" and "HyperX Cloud Alpha 2 Wireless Chat"
/// (the station's audio codec, USB `VID_03F0&PID_0ABE`, interfaces 3 and 0). Windows may put a
/// number in front ("2- HyperX ...") when it has seen the same device before.
const HEADSET_ADAPTER: &str = "hyperx cloud alpha 2 wireless";

/// One active playback device as Windows lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// Core Audio endpoint id, such as `{0.0.0.00000000}.{a1b2c3d4-0000-4000-8000-000000000001}`.
    pub id: String,
    /// The name Sound settings shows, such as "Headphones (HyperX Cloud Alpha 2 Wireless Game)".
    /// The user can rename the part before the parentheses.
    pub name: String,
    /// The audio adapter behind the device, such as "HyperX Cloud Alpha 2 Wireless Game".
    pub adapter: String,
}

/// Active playback devices and the two defaults, as read from Windows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub endpoints: Vec<Endpoint>,
    /// Endpoint id of the default device (where sound plays).
    pub playback: Option<String>,
    /// Endpoint id of the default communication device (what voice apps use).
    pub communications: Option<String>,
}

/// The headset's two playback channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Game,
    Chat,
}

/// Whether Windows routes sound so the Game/Chat balance works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Routing {
    /// Sound plays on Game and calls go to Chat.
    Ok,
    /// Sound plays on Game, but calls go to another device (named when known), so Chat is unused.
    ChatUnused { communications: Option<String> },
    /// Sound plays on another device (named when known), not on Game.
    NotDefault { playback: Option<String> },
    /// Windows lists neither headset device: the station is unplugged or its devices are off.
    Missing,
    /// Windows could not be asked.
    Unknown,
}

/// Ask Windows now. Never fails: any COM error reads as [`Routing::Unknown`].
pub fn check() -> Routing {
    routing(com::snapshot())
}

fn routing(snapshot: Result<Snapshot, HRESULT>) -> Routing {
    snapshot.map_or(Routing::Unknown, |s| classify(&s))
}

/// Which headset channel an adapter name belongs to, if any.
pub fn channel(adapter: &str) -> Option<Channel> {
    let name = adapter.trim().to_lowercase();
    if !name.contains(HEADSET_ADAPTER) {
        None
    } else if name.ends_with(" game") {
        Some(Channel::Game)
    } else if name.ends_with(" chat") {
        Some(Channel::Chat)
    } else {
        None
    }
}

pub fn classify(snapshot: &Snapshot) -> Routing {
    let find = |id: &Option<String>| {
        id.as_deref().and_then(|id| {
            snapshot
                .endpoints
                .iter()
                .find(|e| e.id.eq_ignore_ascii_case(id))
        })
    };
    let channel_of = |e: Option<&Endpoint>| e.and_then(|e| channel(&e.adapter));
    let name_of = |e: Option<&Endpoint>| e.map(|e| e.name.clone());

    if !snapshot.endpoints.iter().any(|e| channel(&e.adapter).is_some()) {
        return Routing::Missing;
    }
    let playback = find(&snapshot.playback);
    if channel_of(playback) != Some(Channel::Game) {
        return Routing::NotDefault {
            playback: name_of(playback),
        };
    }
    let communications = find(&snapshot.communications);
    if channel_of(communications) != Some(Channel::Chat) {
        return Routing::ChatUnused {
            communications: name_of(communications),
        };
    }
    Routing::Ok
}

/// Core Audio through COM. windows-sys has no COM interfaces, so the few vtable entries used here
/// are declared by hand. Every interface pointer is owned by an [`Interface`], which releases it
/// on every path, and COM is set up for the calling thread only for the length of one read.
mod com {
    use super::{Endpoint, Snapshot};
    use std::ffi::c_void;
    use std::marker::PhantomData;
    use std::ptr::{NonNull, null, null_mut};
    use windows_sys::Win32::Devices::Properties::{
        DEVPKEY_Device_FriendlyName, DEVPKEY_DeviceInterface_FriendlyName, DEVPROPKEY,
    };
    use windows_sys::Win32::Foundation::{E_POINTER, RPC_E_CHANGED_MODE};
    use windows_sys::Win32::Media::Audio::{
        DEVICE_STATE_ACTIVE, EDataFlow, ERole, MMDeviceEnumerator, eCommunications, eConsole,
        eRender,
    };
    use windows_sys::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
    use windows_sys::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize, STGM, STGM_READ,
    };
    use windows_sys::Win32::System::Variant::VT_LPWSTR;
    use windows_sys::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
    use windows_sys::core::{GUID, HRESULT, PWSTR};

    const IID_IMMDEVICE_ENUMERATOR: GUID =
        GUID::from_u128(0xa95664d2_9614_4f35_a746_de8db63617e6);
    /// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)`: no device has that default role.
    const E_NOTFOUND: HRESULT = 0x8007_0490_u32 as HRESULT;
    /// More playback devices than any PC has; a bound for a misbehaving count.
    const MAX_ENDPOINTS: u32 = 256;
    /// Longest name read; endpoint ids and names are far shorter.
    const MAX_TEXT: usize = 4096;

    #[repr(C)]
    struct IUnknownVtbl {
        _query_interface: usize,
        _add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct EnumeratorVtbl {
        _unknown: IUnknownVtbl,
        enum_audio_endpoints:
            unsafe extern "system" fn(*mut c_void, EDataFlow, u32, *mut *mut c_void) -> HRESULT,
        get_default_audio_endpoint:
            unsafe extern "system" fn(*mut c_void, EDataFlow, ERole, *mut *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    struct CollectionVtbl {
        _unknown: IUnknownVtbl,
        get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
        item: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    struct DeviceVtbl {
        _unknown: IUnknownVtbl,
        _activate: usize,
        open_property_store: unsafe extern "system" fn(*mut c_void, STGM, *mut *mut c_void) -> HRESULT,
        get_id: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    }

    #[repr(C)]
    struct PropertyStoreVtbl {
        _unknown: IUnknownVtbl,
        _get_count: usize,
        _get_at: usize,
        get_value:
            unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> HRESULT,
    }

    /// One owned reference to a COM interface whose vtable starts like `V`; released on drop.
    struct Interface<V> {
        ptr: NonNull<c_void>,
        _vtbl: PhantomData<V>,
    }

    impl<V> Interface<V> {
        /// Take the reference a COM call returned through its out-parameter.
        fn returned(hr: HRESULT, ptr: *mut c_void) -> Result<Self, HRESULT> {
            if hr < 0 {
                return Err(hr);
            }
            let ptr = NonNull::new(ptr).ok_or(E_POINTER)?;
            Ok(Self {
                ptr,
                _vtbl: PhantomData,
            })
        }

        fn raw(&self) -> *mut c_void {
            self.ptr.as_ptr()
        }

        fn vtbl(&self) -> &V {
            // SAFETY: a COM object starts with a pointer to its vtable, and `V` is only ever the
            // layout of the interface that was asked for.
            unsafe { &**self.ptr.as_ptr().cast::<*const V>() }
        }
    }

    impl<V> Drop for Interface<V> {
        fn drop(&mut self) {
            // SAFETY: every COM vtable starts with IUnknown, and this reference is owned.
            unsafe {
                let unknown = &**self.ptr.as_ptr().cast::<*const IUnknownVtbl>();
                (unknown.release)(self.ptr.as_ptr());
            }
        }
    }

    /// COM on the calling thread for one read; undone on drop if this read started it.
    struct Apartment {
        started: bool,
    }

    impl Apartment {
        fn enter() -> Result<Self, HRESULT> {
            // SAFETY: no pointers; a success is balanced by `CoUninitialize` in `drop`.
            let hr = unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
            if hr >= 0 {
                // S_OK, or S_FALSE when COM was already on: both need one CoUninitialize.
                Ok(Self { started: true })
            } else if hr == RPC_E_CHANGED_MODE {
                // The thread already runs single-threaded COM, which Core Audio also works in.
                Ok(Self { started: false })
            } else {
                Err(hr)
            }
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.started {
                // SAFETY: balances the successful CoInitializeEx in `enter`.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Read the active playback devices and both defaults.
    pub(super) fn snapshot() -> Result<Snapshot, HRESULT> {
        // Declared first so it is dropped last, after every interface is released.
        let _apartment = Apartment::enter()?;
        let mut ptr = null_mut();
        // SAFETY: valid class and interface ids and an out-pointer to a local.
        let hr = unsafe {
            CoCreateInstance(
                &MMDeviceEnumerator,
                null_mut(),
                CLSCTX_ALL,
                &IID_IMMDEVICE_ENUMERATOR,
                &mut ptr,
            )
        };
        let enumerator = Interface::<EnumeratorVtbl>::returned(hr, ptr)?;
        let endpoints = render_endpoints(&enumerator)?;
        let playback = default_render(&enumerator, eConsole)?;
        let communications = default_render(&enumerator, eCommunications)?;
        Ok(Snapshot {
            endpoints,
            playback,
            communications,
        })
    }

    fn render_endpoints(enumerator: &Interface<EnumeratorVtbl>) -> Result<Vec<Endpoint>, HRESULT> {
        let mut ptr = null_mut();
        // SAFETY: the enumerator is alive and the out-pointer is a local.
        let hr = unsafe {
            (enumerator.vtbl().enum_audio_endpoints)(
                enumerator.raw(),
                eRender,
                DEVICE_STATE_ACTIVE,
                &mut ptr,
            )
        };
        let devices = Interface::<CollectionVtbl>::returned(hr, ptr)?;
        let mut count = 0;
        // SAFETY: the collection is alive and the out-pointer is a local.
        let hr = unsafe { (devices.vtbl().get_count)(devices.raw(), &mut count) };
        if hr < 0 {
            return Err(hr);
        }
        let mut endpoints = Vec::new();
        for i in 0..count.min(MAX_ENDPOINTS) {
            let mut ptr = null_mut();
            // SAFETY: the collection is alive and the out-pointer is a local.
            let hr = unsafe { (devices.vtbl().item)(devices.raw(), i, &mut ptr) };
            // A device that went away since the count is skipped.
            if let Ok(device) = Interface::<DeviceVtbl>::returned(hr, ptr)
                && let Ok(id) = device_id(&device)
            {
                endpoints.push(describe(&device, id));
            }
        }
        Ok(endpoints)
    }

    /// The default playback device for `role`; `None` when Windows has none.
    fn default_render(
        enumerator: &Interface<EnumeratorVtbl>,
        role: ERole,
    ) -> Result<Option<String>, HRESULT> {
        let mut ptr = null_mut();
        // SAFETY: the enumerator is alive and the out-pointer is a local.
        let hr = unsafe {
            (enumerator.vtbl().get_default_audio_endpoint)(enumerator.raw(), eRender, role, &mut ptr)
        };
        if hr == E_NOTFOUND {
            return Ok(None);
        }
        let device = Interface::<DeviceVtbl>::returned(hr, ptr)?;
        device_id(&device).map(Some)
    }

    fn device_id(device: &Interface<DeviceVtbl>) -> Result<String, HRESULT> {
        let mut id: PWSTR = null_mut();
        // SAFETY: the device is alive and the out-pointer is a local.
        let hr = unsafe { (device.vtbl().get_id)(device.raw(), &mut id) };
        if hr < 0 {
            return Err(hr);
        }
        if id.is_null() {
            return Err(E_POINTER);
        }
        // SAFETY: GetId returned a NUL-terminated string allocated with CoTaskMemAlloc, which is
        // read once and then freed.
        unsafe {
            let text = wide_text(id);
            CoTaskMemFree(id.cast_const().cast());
            Ok(text)
        }
    }

    /// Name and adapter of a device; empty when Windows does not say.
    fn describe(device: &Interface<DeviceVtbl>, id: String) -> Endpoint {
        let mut ptr = null_mut();
        // SAFETY: the device is alive and the out-pointer is a local.
        let hr = unsafe { (device.vtbl().open_property_store)(device.raw(), STGM_READ, &mut ptr) };
        let (name, adapter) = match Interface::<PropertyStoreVtbl>::returned(hr, ptr) {
            Ok(store) => (
                text_property(&store, &DEVPKEY_Device_FriendlyName),
                text_property(&store, &DEVPKEY_DeviceInterface_FriendlyName),
            ),
            Err(_) => (String::new(), String::new()),
        };
        Endpoint { id, name, adapter }
    }

    fn text_property(store: &Interface<PropertyStoreVtbl>, key: &DEVPROPKEY) -> String {
        let key = PROPERTYKEY {
            fmtid: key.fmtid,
            pid: key.pid,
        };
        // SAFETY: an all-zero PROPVARIANT is VT_EMPTY.
        let mut value: PROPVARIANT = unsafe { std::mem::zeroed() };
        // SAFETY: the store is alive; `key` and `value` are locals. GetValue leaves `value`
        // VT_EMPTY or fills it, and PropVariantClear frees whatever it holds either way. A string
        // is read only when the tag says it is one.
        unsafe {
            let hr = (store.vtbl().get_value)(store.raw(), &key, &mut value);
            let inner = &value.Anonymous.Anonymous;
            let text = if hr >= 0 && inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                wide_text(inner.Anonymous.pwszVal)
            } else {
                String::new()
            };
            PropVariantClear(&mut value);
            text
        }
    }

    /// Copy a NUL-terminated UTF-16 string, at most `MAX_TEXT` characters of it.
    ///
    /// # Safety
    /// `text` must point to a NUL-terminated UTF-16 string.
    unsafe fn wide_text(text: *const u16) -> String {
        let mut len = 0;
        // SAFETY: reads stop at the terminating NUL, which the caller guarantees.
        while len < MAX_TEXT && unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: the first `len` characters were just read.
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::Foundation::{S_FALSE, S_OK};
        use windows_sys::Win32::System::Com::COINIT_APARTMENTTHREADED;

        fn init(mode: i32) -> HRESULT {
            // SAFETY: no pointers; each test balances its own successful calls.
            unsafe { CoInitializeEx(null(), mode as u32) }
        }

        fn uninit() {
            // SAFETY: called once per successful `init` in the tests below.
            unsafe { CoUninitialize() };
        }

        // Read only: lists this PC's playback devices and defaults, changes nothing. Whatever
        // Windows answers (no audio service on a build machine included), the read returns, and
        // COM on the thread is left exactly as it was.
        #[test]
        fn a_real_read_returns_and_leaves_com_on_the_thread_as_it_was() {
            std::thread::spawn(|| {
                let _ = super::super::check();
                // A read that left COM on would make this S_FALSE.
                assert_eq!(init(COINIT_MULTITHREADED), S_OK);
                uninit();
            })
            .join()
            .unwrap();

            std::thread::spawn(|| {
                assert_eq!(init(COINIT_APARTMENTTHREADED), S_OK);
                let _ = super::super::check();
                // Still on: the read must not undo COM it did not start.
                assert_eq!(init(COINIT_APARTMENTTHREADED), S_FALSE);
                uninit();
                uninit();
            })
            .join()
            .unwrap();
        }

        #[test]
        fn text_is_read_up_to_the_terminator() {
            let wide: Vec<u16> = "Headphones (HyperX)\0junk".encode_utf16().collect();
            // SAFETY: the buffer holds a NUL.
            assert_eq!(unsafe { wide_text(wide.as_ptr()) }, "Headphones (HyperX)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{E_FAIL, RPC_E_CHANGED_MODE};

    // Made-up playback devices shaped like the ones Windows lists: the headset's device and
    // adapter names are the real ones, every endpoint id and the other devices are synthetic.
    const GAME: &str = "{0.0.0.00000000}.{a1b2c3d4-0000-4000-8000-000000000001}";
    const CHAT: &str = "{0.0.0.00000000}.{a1b2c3d4-0000-4000-8000-000000000002}";
    const SPEAKERS: &str = "{0.0.0.00000000}.{a1b2c3d4-0000-4000-8000-000000000003}";
    const MONITOR: &str = "{0.0.0.00000000}.{a1b2c3d4-0000-4000-8000-000000000004}";

    fn endpoint(id: &str, name: &str, adapter: &str) -> Endpoint {
        Endpoint {
            id: id.to_owned(),
            name: name.to_owned(),
            adapter: adapter.to_owned(),
        }
    }

    fn other_devices() -> Vec<Endpoint> {
        vec![
            endpoint(SPEAKERS, "Speakers (USB Audio Device)", "USB Audio Device"),
            endpoint(
                MONITOR,
                "Monitor (NVIDIA High Definition Audio)",
                "NVIDIA High Definition Audio",
            ),
        ]
    }

    fn with_headset() -> Vec<Endpoint> {
        let mut all = other_devices();
        all.push(endpoint(
            CHAT,
            "Headset Earphone (HyperX Cloud Alpha 2 Wireless Chat)",
            "HyperX Cloud Alpha 2 Wireless Chat",
        ));
        all.push(endpoint(
            GAME,
            "Headphones (HyperX Cloud Alpha 2 Wireless Game)",
            "HyperX Cloud Alpha 2 Wireless Game",
        ));
        all
    }

    fn snapshot(playback: Option<&str>, communications: Option<&str>) -> Snapshot {
        Snapshot {
            endpoints: with_headset(),
            playback: playback.map(str::to_owned),
            communications: communications.map(str::to_owned),
        }
    }

    #[test]
    fn game_for_sound_and_chat_for_calls_is_ok() {
        assert_eq!(classify(&snapshot(Some(GAME), Some(CHAT))), Routing::Ok);
        // Endpoint ids compare without regard to case.
        let upper = snapshot(Some(&GAME.to_uppercase()), Some(&CHAT.to_uppercase()));
        assert_eq!(classify(&upper), Routing::Ok);
        // A renamed device still counts: its adapter keeps the headset's name.
        let mut renamed = snapshot(Some(GAME), Some(CHAT));
        renamed.endpoints[3].name = "Desk headset (HyperX Cloud Alpha 2 Wireless Game)".to_owned();
        assert_eq!(classify(&renamed), Routing::Ok);
    }

    #[test]
    fn calls_on_any_other_device_leave_chat_unused() {
        for (communications, named) in [
            (Some(SPEAKERS), Some("Speakers (USB Audio Device)")),
            (Some(GAME), Some("Headphones (HyperX Cloud Alpha 2 Wireless Game)")),
            (Some("{0.0.0.00000000}.{gone}"), None),
            (None, None),
        ] {
            assert_eq!(
                classify(&snapshot(Some(GAME), communications)),
                Routing::ChatUnused {
                    communications: named.map(str::to_owned)
                },
                "{communications:?}"
            );
        }
    }

    #[test]
    fn sound_on_any_device_but_game_is_not_the_default() {
        for (playback, named) in [
            (Some(MONITOR), Some("Monitor (NVIDIA High Definition Audio)")),
            (Some(SPEAKERS), Some("Speakers (USB Audio Device)")),
            // Game sound on the Chat channel would move with the balance too.
            (Some(CHAT), Some("Headset Earphone (HyperX Cloud Alpha 2 Wireless Chat)")),
            (Some("{0.0.0.00000000}.{gone}"), None),
            (None, None),
        ] {
            // The playback default decides first, whatever calls use.
            for communications in [Some(CHAT), Some(SPEAKERS)] {
                assert_eq!(
                    classify(&snapshot(playback, communications)),
                    Routing::NotDefault {
                        playback: named.map(str::to_owned)
                    },
                    "{playback:?} {communications:?}"
                );
            }
        }
    }

    #[test]
    fn without_either_headset_device_routing_is_missing() {
        let unplugged = Snapshot {
            endpoints: other_devices(),
            playback: Some(MONITOR.to_owned()),
            communications: Some(SPEAKERS.to_owned()),
        };
        assert_eq!(classify(&unplugged), Routing::Missing);
        assert_eq!(classify(&Snapshot::default()), Routing::Missing);

        // Chat turned off in Sound settings: the headset is still there, Chat cannot be used.
        let mut chat_off = snapshot(Some(GAME), Some(SPEAKERS));
        chat_off.endpoints.retain(|e| e.id != CHAT);
        assert_eq!(
            classify(&chat_off),
            Routing::ChatUnused {
                communications: Some("Speakers (USB Audio Device)".to_owned())
            }
        );
    }

    #[test]
    fn channels_are_told_apart_by_adapter_name() {
        for (adapter, expected) in [
            ("HyperX Cloud Alpha 2 Wireless Game", Some(Channel::Game)),
            ("HyperX Cloud Alpha 2 Wireless Chat", Some(Channel::Chat)),
            ("2- HyperX Cloud Alpha 2 Wireless Chat", Some(Channel::Chat)),
            (" hyperx cloud alpha 2 wireless GAME ", Some(Channel::Game)),
            ("HyperX Cloud Alpha 2 Wireless", None),
            ("HyperX Cloud Alpha Wireless Game", None),
            ("USB Audio Device", None),
            ("Game Capture HD60 S", None),
            ("", None),
        ] {
            assert_eq!(channel(adapter), expected, "{adapter:?}");
        }
    }

    #[test]
    fn a_failed_read_is_unknown_not_a_crash() {
        for hr in [E_FAIL, RPC_E_CHANGED_MODE, 0x8007_0490_u32 as HRESULT] {
            assert_eq!(routing(Err(hr)), Routing::Unknown);
        }
        assert_eq!(
            routing(Ok(snapshot(Some(GAME), Some(CHAT)))),
            Routing::Ok
        );
    }
}
