//! Restarting this PC's Wi-Fi card at the TV's request.
//!
//! The card's driver sometimes gets into a state in which everything arrives
//! late, and only restarting the card helps. Windows reserves that for
//! administrators, so the user allows it once: that creates a scheduled task
//! which restarts this one card and nothing else. From then on the task can
//! be started without asking.

use anyhow::{Context, Result, anyhow, bail};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_DNS_SERVER, GetAdaptersAddresses, IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, w};

/// The command that sets this up, run as administrator by `ask_to_allow`.
pub const COMMAND: &str = "allow-wifi-restart";
const TASK: &str = "Mestream restart Wi-Fi";

/// Windows' own programs are started by their full path, so that nothing
/// else of the same name can take their place.
fn system_program(name: &str) -> Result<PathBuf> {
    let mut path = [0u16; 260];
    // SAFETY: fills the buffer and says how much of it.
    let length = unsafe { GetSystemDirectoryW(Some(&mut path)) } as usize;
    if length == 0 || length > path.len() {
        bail!("cannot tell where Windows is installed");
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&path[..length])).join(name))
}

fn schtasks(arguments: &[&str]) -> Result<()> {
    let output = Command::new(system_program("schtasks.exe")?)
        .args(arguments)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .context("could not start schtasks")?;
    if !output.status.success() {
        bail!("schtasks {}: {}", arguments[0], String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// Whether the user has allowed the restart.
pub fn is_allowed() -> bool {
    schtasks(&["/query", "/tn", TASK]).is_ok()
}

/// Restarts the card. The network is gone for a few seconds afterwards.
pub fn restart() -> Result<()> {
    schtasks(&["/run", "/tn", TASK])
}

/// Windows' identifier for the Wi-Fi card in use, as the device manager knows it.
fn card() -> Result<String> {
    // SAFETY: the list is read only while `room`, which it lives in, does.
    // The room is made of u64s because the entries hold pointers.
    unsafe {
        let mut bytes = 32 * 1024;
        let mut room: Vec<u64> = Vec::new();
        for _ in 0..3 {
            room = vec![0; (bytes as usize).div_ceil(8)];
            let list = room.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
            if GetAdaptersAddresses(0, GAA_FLAG_SKIP_DNS_SERVER, None, Some(list), &mut bytes) == ERROR_SUCCESS.0 {
                break;
            }
            room.clear(); // too small: `bytes` now says how much it takes
        }
        let mut adapter = room.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !room.is_empty() && !adapter.is_null() {
            let entry = &*adapter;
            if entry.IfType == IF_TYPE_IEEE80211 && entry.OperStatus == IfOperStatusUp {
                return device_of(&entry.AdapterName.to_string()?);
            }
            adapter = entry.Next;
        }
        Err(anyhow!("this PC is not connected over Wi-Fi"))
    }
}

/// The device behind a network adapter, given the adapter's identifier.
fn device_of(adapter: &str) -> Result<String> {
    let key = format!(
        r"SYSTEM\CurrentControlSet\Control\Network\{{4D36E972-E325-11CE-BFC1-08002BE10318}}\{adapter}\Connection"
    );
    let mut value = [0u16; 512];
    let mut bytes = size_of_val(&value) as u32;
    // SAFETY: `bytes` is the size of `value`; Windows ends the text with a zero.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(key),
            w!("PnpInstanceID"),
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .context("the Wi-Fi card is not registered")?;
        Ok(PCWSTR(value.as_ptr()).to_string()?)
    }
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The task as Windows wants it described. It runs out of sight (S4U), and on
/// battery too, which tasks by default do not.
fn description(user: &str, program: &str, device: &str) -> String {
    let (user, program, device) = (escaped(user), escaped(program), escaped(device));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Lets Mestream on a TV restart this PC's Wi-Fi card.</Description></RegistrationInfo>
  <Principals><Principal id="User">
    <UserId>{user}</UserId><LogonType>S4U</LogonType><RunLevel>HighestAvailable</RunLevel>
  </Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT1M</ExecutionTimeLimit>
  </Settings>
  <Actions Context="User"><Exec>
    <Command>{program}</Command><Arguments>/restart-device "{device}"</Arguments>
  </Exec></Actions>
</Task>
"#
    )
}

/// Creates the task, or removes it. Needs administrator rights.
pub fn set_allowed(allowed: bool) -> Result<()> {
    if !allowed {
        return schtasks(&["/delete", "/tn", TASK, "/f"]);
    }
    let user = format!("{}\\{}", std::env::var("USERDOMAIN")?, std::env::var("USERNAME")?);
    let program = system_program("pnputil.exe")?;
    let xml = description(&user, &program.to_string_lossy(), &card()?);
    let file = std::env::temp_dir().join(format!("mestream-task-{}.xml", std::process::id()));
    let utf16: Vec<u8> = std::iter::once(0xfeff).chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    std::fs::write(&file, utf16)?;
    let created = schtasks(&["/create", "/tn", TASK, "/xml", &file.to_string_lossy(), "/f"]);
    let _ = std::fs::remove_file(&file);
    created
}

/// Has Windows ask the user for administrator rights and changes the
/// permission with them. Returns once that is done or refused.
pub fn ask_to_allow(allowed: bool) -> Result<()> {
    let program = HSTRING::from(std::env::current_exe()?.as_os_str());
    let arguments = HSTRING::from(format!("{COMMAND} {}", if allowed { "on" } else { "off" }));
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call, and the process handle it returns is closed once.
    unsafe {
        ShellExecuteExW(&mut request)?;
        let mut code = 1;
        WaitForSingleObject(request.hProcess, INFINITE);
        let asked = GetExitCodeProcess(request.hProcess, &mut code);
        let _ = CloseHandle(request.hProcess);
        asked?;
        if code != 0 {
            bail!("setting it up failed");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_restarts_the_named_card_even_on_battery() {
        let xml = description("PC\\Someone", r"C:\Windows\System32\pnputil.exe", r"PCI\VEN_1&DEV_2\3&4");
        assert!(xml.contains(r#"<Arguments>/restart-device "PCI\VEN_1&amp;DEV_2\3&amp;4"</Arguments>"#));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false"));
    }

    #[test]
    fn windows_programs_are_named_by_their_full_path() {
        assert!(system_program("pnputil.exe").unwrap().is_file());
    }
}
