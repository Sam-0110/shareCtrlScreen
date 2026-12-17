//! Finding the Media Foundation transform (MFT) to use: the encoder's and the
//! decoder's shared listing, matched to the GPU of the device they work on.
//!
//! ## Choosing the hardware MFT
//!
//! A PC can have more than one GPU (a discrete card and the processor's
//! integrated graphics), and each registers its own hardware encoder and decoder
//! MFTs. `MFTEnumEx` lists them all with no regard to which GPU a device is on,
//! and an MFT handed a device manager for another GPU's device fails to
//! configure (on the owner's PC, NVIDIA plus AMD integrated graphics, the first
//! hardware encoder listed failed with `E_FAIL`: plans/10 §4 U3.0). So
//! [`hardware`] asks `MFTEnum2` for the MFTs of the device's own adapter
//! (`MFT_ENUM_ADAPTER_LUID`), and the caller tries each in order before
//! Microsoft's software MFT ([`software`]). If `MFTEnum2` fails or lists none
//! for the adapter, every hardware MFT `MFTEnumEx` lists is tried instead, which
//! is what the encoder and the decoder did before, so no PC loses a hardware
//! MFT it had.
//!
//! Encoders are listed by the type they **output** (the compressed format),
//! decoders by the type they **take in**.
//!
//! ## References
//!
//! - `MFTEnum2`: <https://learn.microsoft.com/en-us/windows/win32/api/mfapi/nf-mfapi-mftenum2>
//!   ("discover the hardware MFTs that correspond to a specific video adapter";
//!   `MFT_ENUM_ADAPTER_LUID` requires `MFT_ENUM_FLAG_HARDWARE`, else `E_INVALIDARG`;
//!   no matches is `S_OK` with a count of zero; the caller releases every
//!   `IMFActivate` and frees the array with `CoTaskMemFree`).
//! - `MFTEnumEx` (the same contract for the array):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/mfapi/nf-mfapi-mftenumex>
//! - `MFT_ENUM_ADAPTER_LUID` (a `LUID`, set as a blob as the `MFTEnum2` examples
//!   do; Windows 10 1703 and later):
//!   <https://learn.microsoft.com/en-us/windows/win32/medfound/mft-enum-adapter-luid>
//! - `MFT_FRIENDLY_NAME_Attribute` (set on the `IMFActivate` of a hardware MFT):
//!   <https://learn.microsoft.com/en-us/windows/win32/medfound/mft-friendly-name-attribute>
//! - `IMFActivate::ShutdownObject` ("If you create an object by calling
//!   IMFActivate::ActivateObject, call ShutdownObject when you are done using
//!   the object"):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/mfobjects/nf-mfobjects-imfactivate-shutdownobject>
//! - `IDXGIDevice::GetAdapter` and `DXGI_ADAPTER_DESC::AdapterLuid`:
//!   <https://learn.microsoft.com/en-us/windows/win32/api/dxgi/nf-dxgi-idxgidevice-getadapter>,
//!   <https://learn.microsoft.com/en-us/windows/win32/api/dxgi/ns-dxgi-dxgi_adapter_desc>

use windows::core::{Interface, GUID};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

use crate::Error;

/// Which kind of MFT is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Encoder,
    Decoder,
}

impl Role {
    fn category(self) -> GUID {
        match self {
            Role::Encoder => MFT_CATEGORY_VIDEO_ENCODER,
            Role::Decoder => MFT_CATEGORY_VIDEO_DECODER,
        }
    }

    /// The flags of the hardware search. `MFTEnum2` requires
    /// `MFT_ENUM_FLAG_HARDWARE` whenever `MFT_ENUM_ADAPTER_LUID` is set. The
    /// encoder runs its hardware MFT asynchronously (§5b), so it lists only
    /// asynchronous ones; the decoder keeps the flags it always used.
    fn hardware_flags(self) -> MFT_ENUM_FLAG {
        match self {
            Role::Encoder => MFT_ENUM_FLAG(
                MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_ASYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0,
            ),
            Role::Decoder => {
                MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0)
            }
        }
    }

    /// The device the MFT works on, as the log names it.
    fn device_label(self) -> &'static str {
        match self {
            Role::Encoder => "the capture adapter",
            Role::Decoder => "the video surface's adapter",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Role::Encoder => "encoder",
            Role::Decoder => "decoder",
        }
    }

    /// `(input type, output type)` for the enumeration: an encoder is found by
    /// the compressed type it outputs, a decoder by the one it takes in.
    fn types(
        self,
        info: &MFT_REGISTER_TYPE_INFO,
    ) -> (
        Option<*const MFT_REGISTER_TYPE_INFO>,
        Option<*const MFT_REGISTER_TYPE_INFO>,
    ) {
        match self {
            Role::Encoder => (None, Some(info)),
            Role::Decoder => (Some(info), None),
        }
    }
}

/// The registration info for a video `subtype` (`MFVideoFormat_*`).
fn video(subtype: GUID) -> MFT_REGISTER_TYPE_INFO {
    MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    }
}

/// A hardware MFT that was listed but not yet activated.
pub(crate) struct HardwareMft {
    pub(crate) activate: IMFActivate,
    /// `MFT_FRIENDLY_NAME_Attribute`, quoted, for the log.
    pub(crate) name: String,
}

/// The hardware MFTs of `role` for `subtype` to try, best first: those of
/// `device`'s own adapter, or, when that search fails or finds none, every
/// hardware one. Never an error: an empty list means "use the software MFT",
/// and each failure is logged here.
pub(crate) fn hardware(role: Role, device: &ID3D11Device, subtype: GUID) -> Vec<HardwareMft> {
    let info = video(subtype);
    let (noun, label) = (role.noun(), role.device_label());
    match adapter_of(device) {
        Ok((luid, adapter)) => match enumerate_for_adapter(role, &info, luid) {
            Ok(list) if !list.is_empty() => {
                let list = describe(list);
                tracing::info!("hardware {noun}s for {label} ({adapter}): {}", names(&list));
                return list;
            }
            Ok(_) => tracing::info!(
                "no hardware {noun} listed for {label} ({adapter}); trying every hardware {noun}"
            ),
            Err(e) => tracing::warn!(
                "listing the hardware {noun}s of {label} failed ({e}); trying every hardware \
                 {noun}"
            ),
        },
        Err(e) => tracing::warn!(
            "reading the device's adapter failed ({e}); trying every hardware {noun}"
        ),
    }
    match enumerate(role, &info, role.hardware_flags()) {
        Ok(list) => {
            let list = describe(list);
            tracing::info!("hardware {noun}s on this PC: {}", names(&list));
            list
        }
        Err(e) => {
            tracing::warn!("listing the hardware {noun}s failed ({e})");
            Vec::new()
        }
    }
}

/// Microsoft's software MFT of `role` for `subtype`: the first synchronous MFT
/// listed, as before the hardware MFTs were matched to the adapter.
pub(crate) fn software(role: Role, subtype: GUID) -> Result<Option<IMFActivate>, Error> {
    let list = enumerate(
        role,
        &video(subtype),
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
    )?;
    Ok(list.into_iter().next())
}

/// Whether any MFT of `role` for `subtype` is listed with `flags`, without
/// activating one (the cheap probes behind codec negotiation). A failed
/// enumeration counts as none.
pub(crate) fn any_listed(role: Role, subtype: GUID, flags: MFT_ENUM_FLAG) -> bool {
    enumerate(role, &video(subtype), flags).is_ok_and(|list| !list.is_empty())
}

/// `IMFActivate::ShutdownObject`, logged when it fails: the MFT is being
/// abandoned, so a failure here changes nothing but is worth a line.
pub(crate) fn shutdown(activate: &IMFActivate) {
    // SAFETY: valid activation object; shutting down an object that was never
    // activated, or already shut down, is harmless.
    if let Err(e) = unsafe { activate.ShutdownObject() } {
        tracing::debug!("IMFActivate::ShutdownObject: {e}");
    }
}

/// The adapter `device` was created on: its LUID, and its name for the log.
fn adapter_of(device: &ID3D11Device) -> Result<(LUID, String), Error> {
    let dxgi: IDXGIDevice = device.cast()?;
    // SAFETY: valid DXGI device; the returned adapter is released on drop.
    let desc = unsafe { dxgi.GetAdapter()?.GetDesc()? };
    let len = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..len]);
    let luid = desc.AdapterLuid;
    Ok((
        luid,
        format!("{name}, LUID {:08x}:{:08x}", luid.HighPart, luid.LowPart),
    ))
}

/// `MFTEnum2` restricted to the adapter `luid`.
fn enumerate_for_adapter(
    role: Role,
    info: &MFT_REGISTER_TYPE_INFO,
    luid: LUID,
) -> Result<Vec<IMFActivate>, Error> {
    let (input, output) = role.types(info);
    let mut attrs: Option<IMFAttributes> = None;
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count: u32 = 0;
    // SAFETY: standard attribute store; the LUID is copied in as a blob of its
    // own size, as the MFTEnum2 documentation's examples do. `info` outlives
    // the call. The out-array and count pair follow the MFTEnum2 contract and
    // are taken over below.
    unsafe {
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or(Error::Win(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_POINTER,
        )))?;
        let bytes =
            std::slice::from_raw_parts((&raw const luid).cast::<u8>(), std::mem::size_of::<LUID>());
        attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, bytes)?;
        MFTEnum2(
            role.category(),
            role.hardware_flags(),
            input,
            output,
            &attrs,
            &mut activates,
            &mut count,
        )?;
        Ok(take_activates(activates, count))
    }
}

/// `MFTEnumEx` for MFTs of `role` and `info` in the categories of `flags`.
fn enumerate(
    role: Role,
    info: &MFT_REGISTER_TYPE_INFO,
    flags: MFT_ENUM_FLAG,
) -> Result<Vec<IMFActivate>, Error> {
    crate::encode::ensure_mf_startup();
    let (input, output) = role.types(info);
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count: u32 = 0;
    // SAFETY: `info` outlives the call; the out-array and count pair follow
    // the MFTEnumEx contract and are taken over below.
    unsafe {
        MFTEnumEx(
            role.category(),
            flags,
            input,
            output,
            &mut activates,
            &mut count,
        )?;
        Ok(take_activates(activates, count))
    }
}

/// Take ownership of the `count` references `MFTEnumEx`/`MFTEnum2` returned
/// and free their array. Each slot holds one reference the caller must
/// release; moving it out of the slot gives that reference to the returned
/// `IMFActivate`, so none leaks and none is released twice.
///
/// # Safety
///
/// `activates` and `count` are exactly what one successful `MFTEnumEx` or
/// `MFTEnum2` call returned, and are not used afterwards.
unsafe fn take_activates(activates: *mut Option<IMFActivate>, count: u32) -> Vec<IMFActivate> {
    if activates.is_null() {
        return Vec::new();
    }
    // SAFETY: the enumeration allocated `count` slots (caller's contract).
    let slots = unsafe { std::slice::from_raw_parts_mut(activates, count as usize) };
    let list = slots.iter_mut().filter_map(Option::take).collect();
    // SAFETY: the array came from the enumeration's CoTaskMemAlloc; every
    // slot is now empty.
    unsafe { CoTaskMemFree(Some(activates as *const _)) };
    list
}

fn describe(list: Vec<IMFActivate>) -> Vec<HardwareMft> {
    list.into_iter()
        .map(|activate| {
            let name = friendly_name(&activate);
            HardwareMft { activate, name }
        })
        .collect()
}

fn names(list: &[HardwareMft]) -> String {
    join_names(list.iter().map(|m| m.name.as_str()))
}

/// The names for the log, `none` for an empty list.
fn join_names<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let joined = names.collect::<Vec<_>>().join(", ");
    if joined.is_empty() {
        "none".to_owned()
    } else {
        joined
    }
}

/// `MFT_FRIENDLY_NAME_Attribute`, quoted; `<unnamed MFT>` when absent.
fn friendly_name(activate: &IMFActivate) -> String {
    let mut len = 0u32;
    // SAFETY: GetStringLength then GetString into a buffer one longer, for the
    // terminating NUL, per IMFAttributes::GetString.
    unsafe {
        if activate
            .GetStringLength(&MFT_FRIENDLY_NAME_Attribute)
            .map(|l| len = l)
            .is_err()
        {
            return "<unnamed MFT>".to_owned();
        }
        let mut buf = vec![0u16; len as usize + 1];
        match activate.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None) {
            Ok(()) => format!("\"{}\"", String::from_utf16_lossy(&buf[..len as usize])),
            Err(_) => "<unnamed MFT>".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An encoder is found by its output type, a decoder by its input type,
    /// each in its own category; both hardware searches carry the flag
    /// `MFTEnum2` requires with an adapter LUID.
    #[test]
    fn each_role_is_listed_by_its_own_side_and_category() {
        let info = video(MFVideoFormat_H264);
        let (input, output) = Role::Encoder.types(&info);
        assert!(input.is_none() && output.is_some());
        let (input, output) = Role::Decoder.types(&info);
        assert!(input.is_some() && output.is_none());
        assert_eq!(Role::Encoder.category(), MFT_CATEGORY_VIDEO_ENCODER);
        assert_eq!(Role::Decoder.category(), MFT_CATEGORY_VIDEO_DECODER);
        for role in [Role::Encoder, Role::Decoder] {
            assert_ne!(role.hardware_flags().0 & MFT_ENUM_FLAG_HARDWARE.0, 0);
        }
        // The encoder's search is unchanged by the move into this module.
        assert_ne!(
            Role::Encoder.hardware_flags().0 & MFT_ENUM_FLAG_ASYNCMFT.0,
            0
        );
    }

    #[test]
    fn names_join_or_say_none() {
        assert_eq!(join_names(std::iter::empty()), "none");
        assert_eq!(join_names(["\"A\"", "\"B\""].into_iter()), "\"A\", \"B\"");
    }
}
