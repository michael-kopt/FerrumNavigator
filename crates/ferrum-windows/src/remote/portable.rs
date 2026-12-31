//! Phones, tablets and cameras by Windows Portable Devices (WPD), which is
//! what Explorer uses for them, too.
//!
//! A device knows its files by ids, not by paths. The ids come from listings
//! of the folders on the way, which are kept: what is in a listing is asked
//! for again by its id, and what is not in a recent one is not there.
//!
//! Thread contract: every function may be called from any thread, and may
//! take long. The objects are those of `PortableDeviceFTM`, made for use from
//! any thread; [`register`] keeps a multithreaded apartment for the threads
//! that have none.

use std::collections::HashMap;
use std::ffi::{OsStr, c_void};
use std::io::{self, Read};
use std::mem::ManuallyDrop;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use ferrum_core::remote::device::{self, Contents, Devices, Sink, usable_name};
use ferrum_core::{Attributes, Entry, EntryKind};
use windows::Win32::Devices::PortableDevices::*;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BUSY, ERROR_DEVICE_NOT_CONNECTED, ERROR_FILE_NOT_FOUND,
    ERROR_GEN_FAILURE, ERROR_NOT_FOUND, ERROR_NOT_READY, ERROR_NOT_SUPPORTED, PROPERTYKEY,
    SYSTEMTIME,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoIncrementMTAUsage, CoTaskMemFree, IStream,
    STGC_DEFAULT, STGM_READ,
};
use windows::Win32::System::Variant::{
    SystemTimeToVariantTime, VT_DATE, VT_LPWSTR, VariantTimeToSystemTime,
};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PWSTR, Result};

use crate::ui::format::{from_clock, to_clock};

/// How long a listing says what is not in a folder, at least.
const FRESH: Duration = Duration::from_secs(10);
/// It says so longer where reading it takes long.
const FRESH_TIMES: u32 = 20;
/// Folders whose listings are kept.
const LISTINGS: usize = 200;

/// Lets [`device`] reach the devices of this computer.
pub fn register() {
    // SAFETY: the apartment is kept until the program ends.
    let _ = unsafe { CoIncrementMTAUsage() };
    device::register(device::Kind::Device, Arc::new(Portable::default()));
}

/// Files may be larger than a piece, and small ones come in one.
const PIECE: std::ops::RangeInclusive<u32> = 64 * 1024..=4 * 1024 * 1024;

#[derive(Default)]
struct Portable {
    /// Open devices by name in lower case.
    open: Mutex<HashMap<String, Arc<Phone>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The connected devices: name and system id. Drives are left out: a memory
/// stick has a letter.
fn connected() -> Result<Vec<(String, String)>> {
    let mut found: Vec<(String, String)> = Vec::new();
    // SAFETY: plain COM calls with live out-parameters. The ids are freed by
    // `take`, once each.
    unsafe {
        let manager: IPortableDeviceManager =
            CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER)?;
        let mut count = 0;
        manager.GetDevices(std::ptr::null_mut(), &mut count)?;
        if count == 0 {
            return Ok(found);
        }
        let mut ids = vec![PWSTR::null(); count as usize];
        manager.GetDevices(ids.as_mut_ptr(), &mut count)?;
        for id in ids.into_iter().take(count as usize).map(|id| take(id)) {
            if is_drive(&id) {
                continue;
            }
            let name = name_of(&manager, &id).unwrap_or_else(|| "Device".to_owned());
            let name = usable_name(name.trim());
            let taken = |name: &str| found.iter().any(|(n, _)| n.eq_ignore_ascii_case(name));
            let mut free = name.clone();
            for number in 2.. {
                if !taken(&free) {
                    break;
                }
                free = format!("{name} ({number})");
            }
            found.push((free, id));
        }
    }
    Ok(found)
}

/// Whether Windows made the device up from a drive.
fn is_drive(id: &str) -> bool {
    id.to_ascii_lowercase().contains("wpdbusenum") && !every_device()
}

/// Set to test with a memory stick for want of a phone.
fn every_device() -> bool {
    std::env::var_os("FERRUM_DRIVES_AS_DEVICES").is_some()
}

fn name_of(manager: &IPortableDeviceManager, id: &str) -> Option<String> {
    let id = HSTRING::from(id);
    let ask = |friendly: bool| {
        let mut length = 0;
        let told = |to: PWSTR, length: &mut u32| {
            // SAFETY: `to` is null or has room for `length` characters.
            unsafe {
                match friendly {
                    true => manager.GetDeviceFriendlyName(&id, to, length),
                    false => manager.GetDeviceDescription(&id, to, length),
                }
            }
        };
        // Without room it tells the length, some drivers with an error.
        let _ = told(PWSTR::null(), &mut length);
        let mut name = vec![0u16; length as usize + 1];
        length = name.len() as u32;
        told(PWSTR(name.as_mut_ptr()), &mut length).ok()?;
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        let name = String::from_utf16_lossy(&name[..end]);
        (!name.trim().is_empty()).then_some(name)
    };
    ask(true).or_else(|| ask(false))
}

/// Takes over a string that the system gave.
///
/// # Safety
/// `text` is null, or a string from the COM allocator that nobody else frees.
unsafe fn take(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: as the caller promises.
    unsafe {
        let copy = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

/// An open device.
struct Phone {
    system_id: String,
    device: IPortableDevice,
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
    resources: IPortableDeviceResources,
    /// What is asked about each item.
    keys: IPortableDeviceKeyCollection,
    /// By folder in lower case.
    listings: Mutex<HashMap<String, Listing>>,
}

// SAFETY: PortableDeviceFTM objects aggregate the free-threaded marshaler and
// may be called from any thread; the key collection is only read after it was
// filled.
unsafe impl Send for Phone {}
// SAFETY: as above.
unsafe impl Sync for Phone {}

impl Drop for Phone {
    fn drop(&mut self) {
        // SAFETY: nothing uses the device any more.
        let _ = unsafe { self.device.Close() };
    }
}

#[derive(Clone)]
struct Item {
    id: String,
    entry: Entry,
}

struct Listing {
    read: Instant,
    /// For how long what is missing here is known not to be there.
    fresh: Duration,
    /// By name in lower case.
    items: HashMap<String, Item>,
}

fn key_of(path: &Path) -> String {
    let text = path.to_string_lossy().to_lowercase();
    text.trim_end_matches('\\').to_owned()
}

fn name_key(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().to_lowercase()
}

impl Phone {
    fn open(system_id: &str) -> io::Result<Self> {
        let failed = |error| explain(&error);
        // SAFETY: plain COM calls with live arguments.
        unsafe {
            let new_values = || values().map_err(failed);
            let device: IPortableDevice =
                CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER).map_err(failed)?;
            let about = new_values()?;
            let _ = about.SetStringValue(&WPD_CLIENT_NAME, &HSTRING::from("Ferrum Navigator"));
            let _ = about.SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1);
            let _ = about.SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0);
            let _ = about.SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0);
            let id = HSTRING::from(system_id);
            if device.Open(&id, &about).is_err() {
                // Some can only be read.
                const GENERIC_READ: u32 = 0x8000_0000;
                let _ = about.SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, GENERIC_READ);
                device.Open(&id, &about).map_err(failed)?;
            }
            let content = device.Content().map_err(failed)?;
            let keys: IPortableDeviceKeyCollection =
                CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)
                    .map_err(failed)?;
            for key in [
                WPD_OBJECT_NAME,
                WPD_OBJECT_ORIGINAL_FILE_NAME,
                WPD_OBJECT_CONTENT_TYPE,
                WPD_FUNCTIONAL_OBJECT_CATEGORY,
                WPD_OBJECT_SIZE,
                WPD_OBJECT_DATE_MODIFIED,
                WPD_OBJECT_ISHIDDEN,
                WPD_OBJECT_ISSYSTEM,
            ] {
                keys.Add(&key).map_err(failed)?;
            }
            Ok(Self {
                system_id: system_id.to_owned(),
                properties: content.Properties().map_err(failed)?,
                resources: content.Transfer().map_err(failed)?,
                device,
                content,
                keys,
                listings: Mutex::default(),
            })
        }
    }

    /// What the device says about an item. `None` for what is no file, folder
    /// or storage.
    fn item(&self, id: &str) -> Result<Option<Item>> {
        // SAFETY: a live object and arguments that outlive the calls; strings
        // are taken over once.
        unsafe {
            let values = self.properties.GetValues(&HSTRING::from(id), &self.keys)?;
            let text = |key: &PROPERTYKEY| {
                let text = values.GetStringValue(key).ok().map(|text| take(text));
                text.filter(|text| !text.is_empty())
            };
            let kind = values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE);
            let kind = kind.unwrap_or(WPD_CONTENT_TYPE_GENERIC_FILE);
            let functional = kind == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT;
            if functional {
                let category = values.GetGuidValue(&WPD_FUNCTIONAL_OBJECT_CATEGORY);
                if category.is_ok_and(|c| c != WPD_FUNCTIONAL_CATEGORY_STORAGE) {
                    return Ok(None);
                }
            }
            let name = match functional {
                true => text(&WPD_OBJECT_NAME),
                false => text(&WPD_OBJECT_ORIGINAL_FILE_NAME).or_else(|| text(&WPD_OBJECT_NAME)),
            };
            let name = usable_name(&name.unwrap_or_else(|| id.to_owned()));
            let folder = functional || kind == WPD_CONTENT_TYPE_FOLDER;
            let size = match folder {
                true => 0,
                false => values
                    .GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE)
                    .unwrap_or(0),
            };
            let modified = values.GetValue(&WPD_OBJECT_DATE_MODIFIED);
            let modified = modified.ok().as_ref().and_then(date_in);
            let is = |key: &PROPERTYKEY| values.GetBoolValue(key).is_ok_and(|on| on.as_bool());
            let attributes = Attributes {
                hidden: is(&WPD_OBJECT_ISHIDDEN),
                system: is(&WPD_OBJECT_ISSYSTEM),
                ..Attributes::default()
            };
            let kind = match folder {
                true => EntryKind::Directory,
                false => EntryKind::File,
            };
            Ok(Some(Item {
                id: id.to_owned(),
                entry: Entry::new(name.into(), kind, size, modified, attributes),
            }))
        }
    }

    /// Reads a folder and keeps what is in it, unless `sink` stops.
    fn list(&self, dir: &Path, sink: &mut dyn FnMut(Entry) -> ControlFlow<()>) -> io::Result<()> {
        let id = self.folder_id(dir)?;
        let started = Instant::now();
        let failed = |error| explain(&error);
        // SAFETY: a live object and an argument that outlives the call.
        let ids = unsafe { self.content.EnumObjects(0, &HSTRING::from(id), None) };
        let ids = ids.map_err(failed)?;
        let mut items = HashMap::new();
        loop {
            let mut batch = [PWSTR::null(); 64];
            let mut got = 0;
            // SAFETY: the buffer is passed with its length; what it gets is
            // taken over once.
            let batch: Vec<String> = unsafe {
                ids.Next(&mut batch, &mut got).ok().map_err(failed)?;
                let got = batch.into_iter().take(got as usize);
                got.map(|id| take(id)).collect()
            };
            if batch.is_empty() {
                break;
            }
            for id in batch {
                // One that went away meanwhile is no reason to fail.
                let item = match self.item(&id) {
                    Ok(Some(item)) => item,
                    Ok(None) => continue,
                    Err(error) if is_gone(&error) => return Err(explain(&error)),
                    Err(_) => continue,
                };
                let item = unique(item, &items);
                items.insert(item.entry.sort_key().to_owned(), item.clone());
                if sink(item.entry).is_break() {
                    return Ok(());
                }
            }
        }
        if device::is_root(dir) && items.is_empty() {
            return Err(io::Error::other(
                "The device shows no files. Unlock it, choose \"File transfer\" in its USB \
                 settings, and press Ctrl+R here.",
            ));
        }
        let mut listings = lock(&self.listings);
        if listings.len() >= LISTINGS {
            listings.clear();
        }
        let read = Instant::now();
        let fresh = FRESH.max((read - started) * FRESH_TIMES);
        listings.insert(key_of(dir), Listing { read, fresh, items });
        Ok(())
    }

    fn folder_id(&self, dir: &Path) -> io::Result<String> {
        if device::is_root(dir) {
            // SAFETY: a constant string.
            return Ok(unsafe { WPD_DEVICE_OBJECT_ID.to_string() }.unwrap_or_default());
        }
        let item = self.find(dir)?.ok_or(io::ErrorKind::NotFound)?;
        if !item.entry.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(item.id)
    }

    /// The item as listed, whenever that was. `Err` tells whether the listing
    /// is recent enough to say that there is none.
    fn listed(&self, path: &Path) -> std::result::Result<Item, bool> {
        let listings = lock(&self.listings);
        let listing = path.parent().and_then(|dir| listings.get(&key_of(dir)));
        let Some(listing) = listing else {
            return Err(false);
        };
        let item = listing.items.get(&name_key(path)).cloned();
        item.ok_or_else(|| listing.read.elapsed() < listing.fresh)
    }

    fn find(&self, path: &Path) -> io::Result<Option<Item>> {
        match self.listed(path) {
            Ok(item) => return Ok(Some(item)),
            Err(true) => return Ok(None),
            Err(false) => {}
        }
        let Some(dir) = path.parent() else {
            return Ok(None);
        };
        match self.list(dir, &mut |_| ControlFlow::Continue(())) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        }
        Ok(self.listed(path).ok())
    }

    /// The item as it is now.
    fn look(&self, path: &Path) -> io::Result<Option<Item>> {
        let Some(known) = self.find(path)? else {
            return Ok(None);
        };
        match self.item(&known.id) {
            Ok(Some(now)) => {
                // The name may be one that only this program gave.
                let entry = Entry::new(
                    known.entry.name().to_owned(),
                    now.entry.kind(),
                    now.entry.size(),
                    now.entry.modified(),
                    now.entry.attributes(),
                );
                let item = Item { entry, ..now };
                self.note(path, Some(item.clone()));
                Ok(Some(item))
            }
            Err(error) if is_gone(&error) => Err(explain(&error)),
            // Its id is no longer good: another one may have its name.
            _ => {
                self.forget(path.parent().unwrap_or(path));
                self.find(path)
            }
        }
    }

    fn need(&self, path: &Path) -> io::Result<Item> {
        self.look(path)?
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    /// Changes the listing of the folder that `path` is in.
    fn note(&self, path: &Path, item: Option<Item>) {
        let mut listings = lock(&self.listings);
        let listing = path.parent().and_then(|dir| listings.get_mut(&key_of(dir)));
        if let Some(listing) = listing {
            match item {
                Some(item) => listing.items.insert(name_key(path), item),
                None => listing.items.remove(&name_key(path)),
            };
        }
    }

    /// Forgets a folder and all below it.
    fn forget(&self, dir: &Path) {
        let folder = key_of(dir);
        let below = format!("{folder}\\");
        lock(&self.listings).retain(|key, _| *key != folder && !key.starts_with(&below));
    }

    fn read(&self, path: &Path, each: &mut Sink) -> io::Result<()> {
        let item = self.need(path)?;
        let failed = |error| explain(&error);
        let mut stream: Option<IStream> = None;
        let mut best = 0;
        // SAFETY: a live object and arguments that outlive the call.
        unsafe {
            let id = HSTRING::from(&item.id);
            let key = &WPD_RESOURCE_DEFAULT;
            self.resources
                .GetStream(&id, key, STGM_READ.0, &mut best, &mut stream)
        }
        .map_err(failed)?;
        let stream = stream.ok_or(io::ErrorKind::UnexpectedEof)?;
        let mut buffer = vec![0u8; best.clamp(*PIECE.start(), *PIECE.end()) as usize];
        let mut done = 0u64;
        loop {
            let mut got = 0;
            // SAFETY: the buffer is passed with its length.
            unsafe {
                let to = buffer.as_mut_ptr().cast::<c_void>();
                stream.Read(to, buffer.len() as u32, Some(&mut got))
            }
            .ok()
            .map_err(failed)?;
            if got == 0 {
                break;
            }
            done += u64::from(got);
            each(&buffer[..got as usize])?;
        }
        // One that was pulled out may just end.
        if done < item.entry.size() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "The device did not give the whole file.",
            ));
        }
        Ok(())
    }

    /// What a new item is told to be.
    fn describe(&self, path: &Path, kind: &GUID) -> io::Result<IPortableDeviceValues> {
        let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let parent = HSTRING::from(self.folder_id(dir)?);
        let name = HSTRING::from(path.file_name().unwrap_or_default());
        // SAFETY: plain COM calls with arguments that outlive them.
        let described = unsafe {
            values().and_then(|values| {
                values.SetStringValue(&WPD_OBJECT_PARENT_ID, &parent)?;
                values.SetStringValue(&WPD_OBJECT_NAME, &name)?;
                values.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &name)?;
                values.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, kind)?;
                Ok(values)
            })
        };
        described.map_err(|error| explain(&error))
    }

    fn write(
        &self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
        from: &mut dyn Read,
    ) -> io::Result<()> {
        let failed = |error| explain(&error);
        let values = self.describe(path, &WPD_CONTENT_TYPE_GENERIC_FILE)?;
        let mut stream: Option<IStream> = None;
        let mut best = 0;
        // SAFETY: plain COM calls with arguments that outlive them.
        unsafe {
            let format = &WPD_OBJECT_FORMAT_UNSPECIFIED;
            let _ = values.SetGuidValue(&WPD_OBJECT_FORMAT, format);
            let size = values.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size);
            size.map_err(failed)?;
            if let Some(date) = modified.and_then(date_of) {
                let _ = values.SetValue(&WPD_OBJECT_DATE_MODIFIED, &*date);
            }
            self.content
                .CreateObjectWithPropertiesAndData(
                    &values,
                    &mut stream,
                    &mut best,
                    std::ptr::null_mut(),
                )
                .map_err(failed)?;
        }
        let stream = stream.ok_or(io::ErrorKind::BrokenPipe)?;
        let buffer = best.clamp(*PIECE.start(), *PIECE.end()) as usize;
        let sent = send(&stream, size, from, buffer).and_then(|()| {
            // SAFETY: a live stream.
            unsafe { stream.Commit(STGC_DEFAULT) }.map_err(failed)
        });
        let data = stream.cast::<IPortableDeviceDataStream>();
        // SAFETY: a live stream; the id is taken over once.
        let id = unsafe {
            let id = |data: IPortableDeviceDataStream| data.GetObjectID().map(|id| take(id));
            if sent.is_err()
                && let Ok(data) = &data
            {
                let _ = data.Cancel();
            }
            data.and_then(id).ok().filter(|id| !id.is_empty())
        };
        drop(stream);
        if let Err(error) = sent {
            // Some keep the part that they got.
            if let Some(id) = id {
                let _ = self.delete(&id, false);
            }
            self.forget(path.parent().unwrap_or(path));
            return Err(error);
        }
        self.made(path, id);
        Ok(())
    }

    /// Notes a new item. A device may have given it another name.
    fn made(&self, path: &Path, id: Option<String>) {
        let item = id.and_then(|id| self.item(&id).ok().flatten());
        match item.filter(|item| item.entry.sort_key() == name_key(path)) {
            Some(item) => self.note(path, Some(item)),
            None => self.forget(path.parent().unwrap_or(path)),
        }
    }

    fn make_folder(&self, path: &Path) -> io::Result<()> {
        let values = self.describe(path, &WPD_CONTENT_TYPE_FOLDER)?;
        let mut id = PWSTR::null();
        // SAFETY: plain COM calls; the id is taken over once.
        let id = unsafe {
            self.content
                .CreateObjectWithPropertiesOnly(&values, &mut id)
                .map_err(|error| explain(&error))?;
            take(id)
        };
        self.made(path, Some(id).filter(|id| !id.is_empty()));
        Ok(())
    }

    fn delete(&self, id: &str, inside: bool) -> io::Result<()> {
        let id = HSTRING::from(id);
        let options = match inside {
            true => PORTABLE_DEVICE_DELETE_WITH_RECURSION,
            false => PORTABLE_DEVICE_DELETE_NO_RECURSION,
        };
        let mut results = None;
        // SAFETY: the collection copies the value, which borrows `id` and is
        // never dropped.
        unsafe {
            let ids: IPortableDevicePropVariantCollection = CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .map_err(|error| explain(&error))?;
            let text = PROPVARIANT_0_0_0 {
                pwszVal: PWSTR(id.as_ptr().cast_mut()),
            };
            ids.Add(&*variant(VT_LPWSTR, text))
                .and_then(|()| self.content.Delete(options.0 as u32, &ids, &mut results))
        }
        .map_err(|error| explain(&error))
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        let item = self.need(path)?;
        let folder = item.entry.is_dir();
        let mut deleted = self.delete(&item.id, folder);
        // It can say that all went well when nothing did.
        if self.item(&item.id).is_ok_and(|there| there.is_some()) {
            if folder {
                // Some only delete empty folders.
                let mut names = Vec::new();
                self.list(path, &mut |entry| {
                    names.push(entry.name().to_owned());
                    ControlFlow::Continue(())
                })?;
                for name in names {
                    self.remove(&path.join(name))?;
                }
                deleted = self.delete(&item.id, false);
            }
            if self.item(&item.id).is_ok_and(|there| there.is_some()) {
                let kept = || io::Error::other("The device did not delete it.");
                return Err(deleted.err().unwrap_or_else(kept));
            }
        }
        if folder {
            self.forget(path);
        }
        self.note(path, None);
        Ok(())
    }

    fn rename(&self, path: &Path, name: &OsStr) -> io::Result<()> {
        let item = self.need(path)?;
        let (id, text) = (HSTRING::from(&item.id), HSTRING::from(name));
        let set = |key: &PROPERTYKEY| -> Result<()> {
            // SAFETY: plain COM calls with arguments that outlive them.
            unsafe {
                let change = values()?;
                change.SetStringValue(key, &text)?;
                let results = self.properties.SetValues(&id, &change)?;
                match results.GetErrorValue(key) {
                    Ok(result) => result.ok(),
                    Err(_) => Ok(()),
                }
            }
        };
        let renamed = set(&WPD_OBJECT_ORIGINAL_FILE_NAME).or_else(|first| {
            // Some know only this one.
            set(&WPD_OBJECT_NAME).map_err(|_| first)
        });
        let dir = path.parent().unwrap_or(path);
        self.forget(path);
        self.forget(dir);
        renamed.map_err(|error| match error.code() {
            code if code == ERROR_NOT_SUPPORTED.to_hresult() => {
                io::Error::other("This device cannot rename files.")
            }
            _ => explain(&error),
        })?;
        match self.find(&dir.join(name))? {
            Some(_) => Ok(()),
            None => Err(io::Error::other("The device did not rename it.")),
        }
    }

    /// Free and whole space of all storages.
    fn space(&self, root: &Path) -> Option<(u64, u64)> {
        let id = self.folder_id(root).ok()?;
        let mut sum = None;
        // SAFETY: plain COM calls; the ids are taken over once.
        unsafe {
            let ids = self.content.EnumObjects(0, &HSTRING::from(id), None).ok()?;
            let mut batch = [PWSTR::null(); 16];
            let mut got = 0;
            ids.Next(&mut batch, &mut got).ok().ok()?;
            for id in batch.into_iter().take(got as usize).map(|id| take(id)) {
                let Ok(values) = self.properties.GetValues(&HSTRING::from(id), None) else {
                    continue;
                };
                let number = |key| values.GetUnsignedLargeIntegerValue(key).ok();
                let free = number(&WPD_STORAGE_FREE_SPACE_IN_BYTES);
                if let (Some(free), Some(all)) = (free, number(&WPD_STORAGE_CAPACITY)) {
                    let (f, a) = sum.unwrap_or((0u64, 0u64));
                    sum = Some((f.saturating_add(free), a.saturating_add(all)));
                }
            }
        }
        sum
    }
}

fn send(stream: &IStream, size: u64, from: &mut dyn Read, piece: usize) -> io::Result<()> {
    let mut buffer = vec![0u8; piece];
    let mut done = 0;
    loop {
        let got = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(got) => got,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let mut rest = &buffer[..got];
        while !rest.is_empty() {
            let mut written = 0;
            // SAFETY: the buffer is passed with its length.
            unsafe {
                let from = rest.as_ptr().cast::<c_void>();
                stream.Write(from, rest.len() as u32, Some(&mut written))
            }
            .ok()
            .map_err(|error| explain(&error))?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            rest = &rest[(written as usize).min(rest.len())..];
        }
        done += got as u64;
    }
    // The device was told the size, and waits for just that.
    if done != size {
        return Err(io::Error::other("The file changed while it was copied."));
    }
    Ok(())
}

fn values() -> Result<IPortableDeviceValues> {
    // SAFETY: a plain COM call.
    unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
}

/// Gives an item a name of its own: a device may have two of the same name,
/// or some that differ only by case.
fn unique(item: Item, others: &HashMap<String, Item>) -> Item {
    if !others.contains_key(item.entry.sort_key()) {
        return item;
    }
    let (stem, extension) = item.entry.display_parts();
    let dot = if extension.is_empty() { "" } else { "." };
    let mut item = item;
    for number in 2.. {
        let name = format!("{stem} [{number}]{dot}{extension}");
        if !others.contains_key(&name.to_lowercase()) {
            let entry = &item.entry;
            item.entry = Entry::new(
                name.into(),
                entry.kind(),
                entry.size(),
                entry.modified(),
                entry.attributes(),
            );
            break;
        }
    }
    item
}

/// Not dropped, because it may borrow.
fn variant(
    vt: windows::Win32::System::Variant::VARENUM,
    value: PROPVARIANT_0_0_0,
) -> ManuallyDrop<PROPVARIANT> {
    ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: value,
            }),
        },
    })
}

/// Devices give dates in local time.
fn date_in(value: &PROPVARIANT) -> Option<SystemTime> {
    // SAFETY: the type says which part is valid.
    let date = unsafe {
        let value = &value.Anonymous.Anonymous;
        (value.vt == VT_DATE).then(|| value.Anonymous.date)?
    };
    let mut t = SYSTEMTIME::default();
    // SAFETY: a live out-parameter.
    if unsafe { VariantTimeToSystemTime(date, &mut t) } == 0 {
        return None;
    }
    // A device without a clock says 1970 or 1980; so be it.
    from_clock([t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond])
}

fn date_of(time: SystemTime) -> Option<ManuallyDrop<PROPVARIANT>> {
    let [year, month, day, hour, minute, second] = to_clock(time)?;
    let time = SYSTEMTIME {
        wYear: year,
        wMonth: month,
        wDay: day,
        wHour: hour,
        wMinute: minute,
        wSecond: second,
        ..Default::default()
    };
    let mut date = 0.0;
    // SAFETY: live arguments.
    let known = unsafe { SystemTimeToVariantTime(&time, &mut date) } != 0;
    known.then(|| variant(VT_DATE, PROPVARIANT_0_0_0 { date }))
}

const NOT_OPEN: HRESULT = HRESULT(0x802A_0002_u32 as i32);

/// Whether the device itself went away.
fn is_gone(error: &windows::core::Error) -> bool {
    let codes = [
        ERROR_DEVICE_NOT_CONNECTED,
        ERROR_NOT_READY,
        ERROR_GEN_FAILURE,
    ];
    error.code() == NOT_OPEN || codes.iter().any(|code| error.code() == code.to_hresult())
}

/// The kind marks a device that has to be opened anew.
fn explain(error: &windows::core::Error) -> io::Error {
    let code = error.code();
    let is = |codes: &[windows::Win32::Foundation::WIN32_ERROR]| {
        codes.iter().any(|known| code == known.to_hresult())
    };
    if is_gone(error) {
        return io::Error::new(
            io::ErrorKind::NotConnected,
            "The device does not answer. Check the cable, unlock the device, and press Ctrl+R.",
        );
    }
    if is(&[ERROR_NOT_FOUND, ERROR_FILE_NOT_FOUND]) {
        return io::ErrorKind::NotFound.into();
    }
    if is(&[ERROR_ACCESS_DENIED]) {
        return io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The device does not allow this.",
        );
    }
    if is(&[ERROR_BUSY]) {
        return io::Error::other("The device is busy. Try again in a moment.");
    }
    if is(&[ERROR_NOT_SUPPORTED]) {
        return io::Error::new(io::ErrorKind::Unsupported, "The device cannot do this.");
    }
    let message = error.message();
    io::Error::other(match message.trim() {
        "" => format!("The device reported error {:#010X}.", code.0),
        known => known.to_owned(),
    })
}

impl Portable {
    /// The device that `path` is on; `anew` when it may have gone or changed.
    fn phone(&self, path: &Path, anew: bool) -> io::Result<Arc<Phone>> {
        let name = device::name_of(path).unwrap_or_default();
        let key = name.to_lowercase();
        let known = lock(&self.open).get(&key).cloned();
        if let Some(phone) = known.as_ref().filter(|_| !anew) {
            return Ok(phone.clone());
        }
        let connected = connected().map_err(|error| explain(&error))?;
        let found = connected.into_iter().find(|(n, _)| n.to_lowercase() == key);
        let Some((_, id)) = found else {
            lock(&self.open).remove(&key);
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                format!("{name} is not connected."),
            ));
        };
        // One that answers is not opened twice: a job may be using it.
        if let Some(phone) = known
            && phone.system_id == id
            && phone.item("DEVICE").is_ok()
        {
            return Ok(phone);
        }
        let phone = Arc::new(Phone::open(&id)?);
        lock(&self.open).insert(key, phone.clone());
        Ok(phone)
    }

    /// Runs `act`, with the device opened anew the next time if it went away.
    fn on<T>(&self, path: &Path, act: impl FnOnce(&Phone) -> io::Result<T>) -> io::Result<T> {
        let phone = self.phone(path, false)?;
        let result = act(&phone);
        if let Err(error) = &result
            && error.kind() == io::ErrorKind::NotConnected
        {
            let mut open = lock(&self.open);
            open.retain(|_, known| !Arc::ptr_eq(known, &phone));
        }
        result
    }
}

impl Devices for Portable {
    fn names(&self) -> Vec<String> {
        let connected = connected().unwrap_or_default();
        connected.into_iter().map(|(name, _)| name).collect()
    }

    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        if device::is_root(dir) {
            self.phone(dir, true)?;
        }
        let mut sent = false;
        let first = self.on(dir, |phone| {
            phone.list(dir, &mut |entry| {
                sent = true;
                sink(entry)
            })
        });
        match first {
            // It was taken off and connected again, or a folder on the way
            // has another id now.
            Err(error)
                if !sent
                    && matches!(
                        error.kind(),
                        io::ErrorKind::NotConnected | io::ErrorKind::NotFound
                    ) =>
            {
                let phone = self.phone(dir, true)?;
                phone.forget(&device::root(&device::name_of(dir).unwrap_or_default()));
                self.on(dir, |phone| phone.list(dir, sink))
            }
            other => other,
        }
    }

    fn stat(&self, path: &Path) -> io::Result<Option<Entry>> {
        let item = self.on(path, |phone| phone.look(path))?;
        Ok(item.map(|item| item.entry))
    }

    fn read(&self, path: &Path, each: &mut Sink) -> io::Result<()> {
        self.on(path, |phone| phone.read(path, each))
    }

    fn write(
        &self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
        from: &mut dyn Contents,
    ) -> io::Result<()> {
        self.on(path, |phone| phone.write(path, size, modified, from))
    }

    fn make_folder(&self, path: &Path) -> io::Result<()> {
        self.on(path, |phone| phone.make_folder(path))
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        self.on(path, |phone| phone.remove(path))
    }

    fn rename(&self, path: &Path, name: &OsStr) -> io::Result<()> {
        self.on(path, |phone| phone.rename(path, name))
    }

    fn space(&self, root: &Path) -> Option<(u64, u64)> {
        self.on(root, |phone| Ok(phone.space(root))).ok()?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn item(name: &str) -> Item {
        let kind = EntryKind::File;
        Item {
            id: name.to_owned(),
            entry: Entry::new(name.into(), kind, 0, None, Attributes::default()),
        }
    }

    #[test]
    fn dates_survive_the_way_there_and_back() {
        let time = UNIX_EPOCH + Duration::from_secs(1_798_000_001);
        let date = date_of(time).unwrap();
        assert_eq!(date_in(&date), Some(time));
        assert_eq!(date_in(&PROPVARIANT::default()), None);
    }

    #[test]
    fn items_of_one_name_can_be_told_apart() {
        let mut items = HashMap::new();
        for name in ["a.txt", "A.txt", "a.txt", "none"] {
            let item = unique(item(name), &items);
            items.insert(item.entry.sort_key().to_owned(), item);
        }
        let mut names: Vec<_> = items.keys().cloned().collect();
        names.sort();
        assert_eq!(names, ["a [2].txt", "a [3].txt", "a.txt", "none"]);
    }

    #[test]
    fn drives_are_no_devices() {
        assert!(is_drive(
            r"\\?\swd#wpdbusenum#_??_usbstor#disk&ven_x#{6ac2}"
        ));
        assert!(!is_drive(r"\\?\usb#vid_18d1&pid_4ee1#abc#{6ac2}"));
    }

    #[test]
    fn a_device_that_is_not_there_is_said_to_be_missing() {
        // SAFETY: the test program ends soon after.
        let _ = unsafe { CoIncrementMTAUsage() };
        let nothing = Portable::default();
        let path = device::root("No such device");
        let error = nothing
            .enumerate(&path, &mut |_| ControlFlow::Continue(()))
            .unwrap_err();
        // Without the media features Windows has no portable devices at all.
        assert!(
            error.kind() == io::ErrorKind::NotConnected || connected().is_err(),
            "{error}"
        );
    }
}
