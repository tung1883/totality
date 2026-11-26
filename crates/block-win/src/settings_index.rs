//! The settings Windows Search finds: `C:\Windows\ImmersiveControlPanel\Settings\AllSystemSettings_{GUID}.xml`, about a
//! thousand entries (Settings pages and classic Control Panel tasks) with their names and search keywords.
//!
//! Names and keywords are resource references (`@shell32.dll,-24202`, `@{windows?ms-resource://...}`) that
//! `SHLoadIndirectString` turns into text in the language of Windows. A classic entry carries the command that opens it;
//! a Settings page only its page id (`SettingsPageNetworkWiFi`), mapped here to its `ms-settings:` address.
//! The file changes only with some Windows updates (the name's GUID may change too, so it is found by pattern).
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinSetting {
    /// unique in the file (`AAA_SettingsPageCortanaPermissions`, `Classic_{GUID}`)
    pub key: String,
    pub name: String,
    /// lower case, separated by spaces
    pub keywords: String,
    /// what `ShellExecute` opens (`ms-settings:network-wifi`, `C:\Windows\system32\rundll32.exe`)
    pub target: String,
    pub params: String,
    /// a classic Control Panel task (true) or a Settings page
    pub classic: bool,
}

/// The settings index of this Windows, if there is one.
pub fn index_file() -> Option<PathBuf> {
    let windir = std::env::var_os("windir").or_else(|| std::env::var_os("SystemRoot"))?;
    let dir = PathBuf::from(windir).join(r"ImmersiveControlPanel\Settings");
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        n.starts_with("allsystemsettings_") && n.ends_with(".xml")
    })
}

/// Every entry of the index that can be opened on this PC, names resolved.
#[cfg(windows)]
pub fn read(path: &Path) -> Vec<WinSetting> {
    // the `ms-resource:` names of Settings pages are read through COM (without it only the classic ones resolve)
    unsafe { windows_sys::Win32::System::Com::CoInitializeEx(std::ptr::null(), 0x2) };
    let Ok(xml) = std::fs::read_to_string(path) else { return Vec::new() };
    let mut out: Vec<WinSetting> = Vec::new();
    for block in xml.split("<SearchableContent>").skip(1) {
        let block = block.split("</SearchableContent>").next().unwrap_or("");
        let Some(e) = parse_entry(block, resolve) else { continue };
        if !out.iter().any(|o| o.name == e.name && o.target == e.target && o.params == e.params) {
            out.push(e);
        }
    }
    out
}

#[cfg(not(windows))]
pub fn read(_path: &Path) -> Vec<WinSetting> {
    Vec::new()
}

/// One `<SearchableContent>` body as an entry; `res` turns a resource reference into text (None when it cannot).
pub(crate) fn parse_entry(block: &str, res: impl Fn(&str) -> Option<String>) -> Option<WinSetting> {
    let key = tag(block, "Filename")?;
    let page = tag(block, "PageID").unwrap_or_default();
    let name = res(&tag(block, "Description")?).filter(|n| !n.trim().is_empty())?;
    let keywords = tag(block, "HighKeywords").and_then(|k| res(&k)).unwrap_or_default().to_lowercase().replace(';', " ");
    if skip(&page, &name) {
        return None;
    }
    let (target, params, classic) = match tag(block, "DeepLink") {
        Some(link) => {
            let link = expand_env(&link);
            let (file, args) = crate::launcher::split_command(&link)?;
            (file, args.unwrap_or_default(), true)
        }
        None => (format!("ms-settings:{}", page_uri(&page).unwrap_or("")), String::new(), false),
    };
    Some(WinSetting { key, name: name.trim().to_string(), keywords, target, params, classic })
}

/// Pages of Surface Hub and HoloLens: in the file, but not on a PC.
fn skip(page: &str, name: &str) -> bool {
    page.starts_with("SettingsPageHolographic") || page.starts_with("SettingsPageWindowsTeam") || page == "SettingsPageEnvironmentPrivacy" || name.contains("Surface Hub")
}

/// The text of the first `<name>...</name>` in `s`, entities decoded.
fn tag(s: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let start = s.find(&open)? + open.len();
    let end = s[start..].find(&format!("</{name}>"))? + start;
    let v = s[start..end].replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&");
    (!v.trim().is_empty()).then(|| v.trim().to_string())
}

/// `%windir%\system32\x.exe` with the variables filled in (unknown ones are left as they are).
fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after = &rest[a + 1..];
        match after.find('%') {
            Some(b) if b > 0 => match std::env::var(&after[..b]) {
                Ok(v) => {
                    out.push_str(&v);
                    rest = &after[b + 1..];
                }
                Err(_) => {
                    out.push('%');
                    rest = after;
                }
            },
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(windows)]
fn resolve(s: &str) -> Option<String> {
    if !s.starts_with('@') {
        return Some(s.to_string());
    }
    let src: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 2048];
    let hr = unsafe { windows_sys::Win32::UI::Shell::SHLoadIndirectString(src.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, std::ptr::null_mut()) };
    if hr < 0 {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// The `ms-settings:` address of a Settings page id (Windows 10 and 11). `None`: not known, opens the Settings home.
pub(crate) fn page_uri(page: &str) -> Option<&'static str> {
    let p = page.strip_prefix("SettingsPage")?;
    Some(match p {
        "About" | "About_New" | "PCSystemInfo" => "about",
        "AccountsEmailApp" => "emailandaccounts",
        "AccountsPicture" | "AccountsWindowsAnywhere" => "yourinfo",
        "AccountsSync" => "sync",
        "AccountsUsers" | "OtherUsers" => "otherusers",
        "Activate" => "activation",
        "AppsDefaults" => "defaultapps",
        "AppsForWebsites" => "appsforwebsites",
        "AppsNotifications" => "notifications",
        "AppsSizes" | "SystemComponents" => "appsfeatures",
        "Audio" => "sound",
        "Background" => "personalization-background",
        "BatterySaver" => "batterysaver",
        "Clipboard" => "clipboard",
        "Colors" => "colors",
        "Continuum" | "PCSystemShellMode" => "tabletmode",
        "CortanaLanguage" => "cortana-language",
        "CortanaPermissions" => "cortana-permissions",
        "CortanaTalkToCortana" => "cortana-talktocortana",
        "DataSenseOverview" => "datausage",
        "DeliveryOptimization" => "delivery-optimization",
        "DeviceEncryption" => "deviceencryption",
        "Devices" | "PCSystemDevices" | "PCSystemDeviceSettings" => "connecteddevices",
        "DevicesPen" => "pen",
        "DevicesPrinters" => "printers",
        "DevicesTouchpad" => "devices-touchpad",
        "EaseOfAccessAudio" => "easeofaccess-audio",
        "EaseOfAccessClosedCaptioning" => "easeofaccess-closedcaptioning",
        "EaseOfAccessColorFilter" => "easeofaccess-colorfilter",
        "EaseOfAccessDisplay" => "easeofaccess-display",
        "EaseOfAccessEyeGaze" => "easeofaccess-eyecontrol",
        "EaseOfAccessHighContrast" => "easeofaccess-highcontrast",
        "EaseOfAccessKeyboard" => "easeofaccess-keyboard",
        "EaseOfAccessMagnifier" => "easeofaccess-magnifier",
        "EaseOfAccessMouse" => "easeofaccess-mouse",
        "EaseOfAccessMousePointer" => "easeofaccess-cursorandpointersize",
        "EaseOfAccessNarrator" => "easeofaccess-narrator",
        "EaseOfAccessSpeechRecognition" => "easeofaccess-speechrecognition",
        "EaseOfAccessTextCursor" => "easeofaccess-cursor",
        "FindMyDevice" => "findmydevice",
        "Flights" => "windowsinsider",
        "Fonts" => "fonts",
        "GameBar" => "gaming-gamebar",
        "GameDVR" => "gaming-gamedvr",
        "GameMode" => "gaming-gamemode",
        "GameXboxNetworking" => "gaming-xboxnetworking",
        "LockScreen" => "lockscreen",
        "ManagePhone" | "ManagePhone2" | "ManagePhone3" => "mobile-devices",
        "Maps" => "maps",
        "MultiTasking" => "multitasking",
        "NetworkAirplaneMode" => "network-airplanemode",
        "NetworkDialup" => "network-dialup",
        "NetworkDirectAccess" => "network-directaccess",
        "NetworkEthernet" => "network-ethernet",
        "NetworkMobileBroadband" => "network-cellular",
        "NetworkMobileHotspot" => "network-mobilehotspot",
        "NetworkProxy" => "network-proxy",
        "NetworkStatus" => "network-status",
        "NetworkVPN" => "network-vpn",
        "NetworkWiFi" => "network-wifi",
        "NetworkWorkplace" | "WorkAccess" => "workplace",
        "OptionalFeatures" => "optionalfeatures",
        "PCSystemAutoPlay" => "autoplay",
        "PCSystemBluetooth" => "bluetooth",
        "PCSystemDisplay" => "display",
        "PrivacyAccountInfo" => "privacy-accountinfo",
        "PrivacyActivityHistory" => "privacy-activityhistory",
        "PrivacyAppDiagnostics" => "privacy-appdiagnostics",
        "PrivacyAppRequestedDownloads" => "privacy-automaticfiledownloads",
        "PrivacyBackgroundApps" => "privacy-backgroundapps",
        "PrivacyBroadFileSystemAccess" => "privacy-broadfilesystemaccess",
        "PrivacyCalendar" => "privacy-calendar",
        "PrivacyCallHistory" => "privacy-callhistory",
        "PrivacyContacts" => "privacy-contacts",
        "PrivacyCustomPeripherals" => "privacy-customdevices",
        "PrivacyDocuments" => "privacy-documents",
        "PrivacyEmail" => "privacy-email",
        "PrivacyGaze" => "privacy-eyetracker",
        "PrivacyGeneral" => "privacy-general",
        "PrivacyLocation" => "privacy-location",
        "PrivacyMessaging" => "privacy-messaging",
        "PrivacyMicrophone" => "privacy-microphone",
        "PrivacyMotionData" => "privacy-motion",
        "PrivacyNotifications" => "privacy-notifications",
        "PrivacyPersonalization" => "privacy-speechtyping",
        "PrivacyPhoneCall" => "privacy-phonecalls",
        "PrivacyPictures" => "privacy-pictures",
        "PrivacyRadios" => "privacy-radios",
        "PrivacySIUFSettings" => "privacy-feedback",
        "PrivacySpeech" => "privacy-speech",
        "PrivacyTasks" => "privacy-tasks",
        "PrivacyVideos" => "privacy-videos",
        "PrivacyVoiceActivation" => "privacy-voiceactivation",
        "PrivacyWebcam" => "privacy-webcam",
        "QuietHours" => "quiethours",
        "RadialController" => "wheel",
        "RemoteDesktop" => "remotedesktop",
        "RestoreDeveloperOptions" => "developers",
        "RestoreMusUpdate" => "windowsupdate",
        "RestoreOneBackup" => "backup",
        "RestoreRestore" => "recovery",
        "ScreenPowerAndSleep" => "powersleep",
        "SearchIndex" => "cortana-windowssearch",
        "SearchPermissionsAndHistory" | "SearchPermissionsAndHistoryObsolete" => "search-permissions",
        "SharedExperiences" => "crossdevice",
        "SignInOptions" => "signinoptions",
        "Speech" => "speech",
        "Start" => "personalization-start",
        "Startup" => "startupapps",
        "StorageSenseStorageOverview" => "storagesense",
        "Taskbar" => "taskbar",
        "Themes" => "themes",
        "TimeRegionDateTime" => "dateandtime",
        "TimeRegionLanguage" => "regionlanguage",
        "TimeRegionRegion" => "regionformatting",
        "TimeRegionSpelling" => "typing",
        "Troubleshoot" => "troubleshoot",
        "Usb" => "usb",
        "Video" => "videoplayback",
        "WindowsDefender" => "windowsdefender",
        "YourFamilyGroup" => "family-group",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(s: &str) -> Option<String> {
        Some(match s {
            "@a" => "Wi-Fi settings".into(),
            "@k" => "wireless;WLAN".into(),
            "@c" => "Offline files".into(),
            "@x" => return None,
            other => other.to_string(),
        })
    }

    #[test]
    fn a_settings_page_opens_its_ms_settings_address() {
        let e = parse_entry("<Filename>AAA_x</Filename><SettingIdentity><PageID>SettingsPageNetworkWiFi</PageID></SettingIdentity><SettingInformation><Description>@a</Description><HighKeywords>@k</HighKeywords></SettingInformation>", res).unwrap();
        assert_eq!((e.name.as_str(), e.keywords.as_str(), e.target.as_str(), e.classic), ("Wi-Fi settings", "wireless wlan", "ms-settings:network-wifi", false));
    }

    #[test]
    fn a_classic_task_opens_its_own_command() {
        std::env::set_var("windir", r"C:\Windows");
        let e = parse_entry(r"<Filename>Classic_{1}</Filename><ApplicationInformation><DeepLink>%windir%\system32\rundll32.exe shell32.dll,Control_RunDLL %windir%\system32\cscui.dll</DeepLink></ApplicationInformation><SettingIdentity><PageID>{9}</PageID></SettingIdentity><SettingInformation><Description>@c</Description></SettingInformation>", res).unwrap();
        assert_eq!(e.target, r"C:\Windows\system32\rundll32.exe");
        assert_eq!(e.params, r"shell32.dll,Control_RunDLL C:\Windows\system32\cscui.dll");
        assert!(e.classic && e.keywords.is_empty());
    }

    #[test]
    fn entries_without_a_name_or_for_other_devices_are_left_out() {
        assert!(parse_entry("<Filename>a</Filename><PageID>SettingsPageAbout</PageID><Description>@x</Description>", res).is_none());
        assert!(parse_entry("<Filename>a</Filename><PageID>SettingsPageHolographicVisuals</PageID><Description>@a</Description>", res).is_none());
        assert!(parse_entry("<Filename>a</Filename><PageID>SettingsPageWindowsTeamLogs</PageID><Description>@a</Description>", res).is_none());
    }

    #[test]
    fn an_unknown_page_opens_the_settings_home_and_entities_are_decoded() {
        let e = parse_entry("<Filename>a</Filename><PageID>SettingsPageSomethingNew</PageID><Description>Sound &amp; volume</Description>", res).unwrap();
        assert_eq!((e.target.as_str(), e.name.as_str()), ("ms-settings:", "Sound & volume"));
    }

    #[test]
    fn variables_are_filled_in() {
        std::env::set_var("BLOCK_TEST_VAR", "X");
        assert_eq!(expand_env("%BLOCK_TEST_VAR%\\a %nope% 50%"), "X\\a %nope% 50%");
    }

    /// Reads this PC's real file (skipped where there is none): most entries have a name and something to open.
    #[cfg(windows)]
    #[test]
    fn reads_this_pcs_settings_index() {
        let Some(p) = index_file() else { return };
        let v = read(&p);
        assert!(v.len() > 300, "only {} entries", v.len());
        assert!(v.iter().any(|e| e.classic) && v.iter().any(|e| e.target.starts_with("ms-settings:") && e.target.len() > 12));
        assert!(v.iter().all(|e| !e.name.is_empty() && !e.target.is_empty()));
    }
}
