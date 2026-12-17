use hbb_common::{anyhow::anyhow, bail, ResultType};
use std::path::Path;
use windows::{
    core::{BSTR, HRESULT, Interface, PCWSTR, PWSTR},
    Win32::{
        Foundation::ERROR_FILE_NOT_FOUND,
        Security::{EqualSid, LookupAccountNameW, PSID, SidTypeUser},
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
            TaskScheduler::{IExecAction, IRegisteredTask, ITaskService, TaskScheduler, TASK_CREATE,
                TASK_DONT_ADD_PRINCIPAL_ACE, TASK_LOGON_S4U, TASK_RUNLEVEL_LUA},
            Variant::VARIANT,
        },
    },
};

const SOURCE: &str = "NearDesk folder synchronization";
const WORKER: &str = "--sync-worker";

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) { unsafe { CoUninitialize() }; }
}

fn task_xml(sid: &str, executable: &Path) -> ResultType<String> {
    let escape = |path: &Path| -> ResultType<String> {
        Ok(path.to_str().ok_or_else(|| anyhow!("Invalid Windows path"))?
            .replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"))
    };
    let parent = escape(executable.parent().ok_or_else(|| anyhow!("Missing install directory"))?)?;
    let path = escape(executable)?;
    Ok(format!(r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<RegistrationInfo><Source>{SOURCE}</Source></RegistrationInfo>
<Triggers><BootTrigger><Enabled>true</Enabled></BootTrigger></Triggers>
<Principals><Principal id="account"><UserId>{sid}</UserId><LogonType>S4U</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><StartWhenAvailable>true</StartWhenAvailable><ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
<RestartOnFailure><Interval>PT1M</Interval><Count>3</Count></RestartOnFailure></Settings>
<Actions Context="account"><Exec><Command>{path}</Command><Arguments>{WORKER}</Arguments><WorkingDirectory>{parent}</WorkingDirectory></Exec></Actions>
</Task>"#))
}

unsafe fn matches_user(account: &BSTR, sid: &str) -> ResultType<bool> {
    if account.to_string() == sid { return Ok(true); }
    // Task Scheduler can return a local or domain account name for an XML UserId SID.
    let name = PCWSTR(account.as_ptr());
    let (mut bytes, mut chars, mut kind) = (0, 0, Default::default());
    let _ = LookupAccountNameW(None, name, None, &mut bytes, None, &mut chars, &mut kind);
    if bytes == 0 { return Ok(false); }
    let mut buffer = vec![0usize; (bytes as usize).div_ceil(std::mem::size_of::<usize>())];
    let account_sid = PSID(buffer.as_mut_ptr().cast());
    let mut domain = vec![0u16; chars as usize];
    LookupAccountNameW(None, name, Some(account_sid), &mut bytes,
        Some(PWSTR(domain.as_mut_ptr())), &mut chars, &mut kind)?;
    let expected = super::super::acl::sid_string_to_local_alloc_guard(sid)?;
    Ok(kind == SidTypeUser && EqualSid(account_sid, PSID(expected.as_sid_ptr())).is_ok())
}

unsafe fn owns_task(task: &IRegisteredTask, sid: &str, executable: &Path) -> ResultType<bool> {
    let definition = task.Definition()?;
    let mut source = BSTR::new();
    definition.RegistrationInfo()?.Source(&mut source)?;
    let principal = definition.Principal()?;
    let mut user = BSTR::new();
    principal.UserId(&mut user)?;
    let (mut logon, mut level) = (Default::default(), Default::default());
    principal.LogonType(&mut logon)?;
    principal.RunLevel(&mut level)?;
    let actions = definition.Actions()?;
    let mut count = 0;
    actions.Count(&mut count)?;
    if count != 1 || source.to_string() != SOURCE || logon != TASK_LOGON_S4U ||
        level != TASK_RUNLEVEL_LUA || !matches_user(&user, sid)? {
        return Ok(false);
    }
    let action: IExecAction = actions.get_Item(1)?.cast()?;
    let (mut path, mut arguments, mut directory) = (BSTR::new(), BSTR::new(), BSTR::new());
    action.Path(&mut path)?;
    action.Arguments(&mut arguments)?;
    action.WorkingDirectory(&mut directory)?;
    Ok(path.to_string().eq_ignore_ascii_case(&executable.to_string_lossy()) && arguments.to_string() == WORKER &&
        executable.parent().is_some_and(|parent| directory.to_string().eq_ignore_ascii_case(&parent.to_string_lossy())))
}

pub(crate) fn is_managed_executable(exe: &Path) -> bool {
    let installed = Path::new(&super::super::get_default_install_path()).join("NearDesk.exe");
    exe == installed && exe.parent().is_some_and(|root| root.join(".neardesk-update/managed.json").is_file())
}

pub(in crate::platform::windows) fn configure(sid: &str, active: bool) -> ResultType<()> {
    let exe = std::env::current_exe()?;
    if !is_managed_executable(&exe) { bail!("Folder sync at boot requires the installed client"); }
    // The caller obtains this SID directly from the service-owned worker process token.
    if !sid.starts_with("S-1-") || !sid[4..].split('-').all(|part|
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())) ||
        matches!(sid, "S-1-5-18" | "S-1-5-19" | "S-1-5-20") {
        bail!("Folder sync at boot requires a user account");
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = Apartment;
        let scheduler: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let empty = VARIANT::default();
        scheduler.Connect(&empty, &empty, &empty, &empty)?;
        let folder = scheduler.GetFolder(&BSTR::from(r"\"))?;
        let name = BSTR::from(format!("NearDesk-folder-sync-{sid}"));
        match folder.GetTask(&name) {
            Ok(task) => {
                if !owns_task(&task, sid, &exe)? { bail!("Folder sync task name is already in use"); }
                if !active { folder.DeleteTask(&name, 0)?; }
            }
            Err(e) if e.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0) => {
                if active {
                    let rights = VARIANT::from("O:SYG:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GR;;;BU)");
                    folder.RegisterTask(&name, &BSTR::from(task_xml(sid, &exe)?),
                        TASK_CREATE.0 | TASK_DONT_ADD_PRINCIPAL_ACE.0,
                        &VARIANT::from(sid), &empty, TASK_LOGON_S4U, &rights)?;
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boot_definition_uses_only_the_enrolled_account_and_installed_worker() {
        let sid = crate::platform::windows::current_process_user_sid_string().unwrap();
        let path = Path::new(r"D:\A & B\NearDesk.exe");
        let xml = task_xml(&sid, path).unwrap();
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let _apartment = Apartment;
            let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER).unwrap();
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty).unwrap();
            let definition = service.NewTask(0).unwrap();
            definition.SetXmlText(&BSTR::from(xml)).unwrap();
            let principal = definition.Principal().unwrap();
            let (mut user, mut logon, mut level) = (BSTR::new(), Default::default(), Default::default());
            principal.UserId(&mut user).unwrap();
            principal.LogonType(&mut logon).unwrap();
            principal.RunLevel(&mut level).unwrap();
            assert!(matches_user(&user, &sid).unwrap());
            assert!(!matches_user(&user, "S-1-5-18").unwrap());
            assert_eq!(logon, TASK_LOGON_S4U);
            assert_eq!(level, TASK_RUNLEVEL_LUA);
            let trigger = definition.Triggers().unwrap().get_Item(1).unwrap();
            let mut kind = Default::default();
            trigger.Type(&mut kind).unwrap();
            assert_eq!(kind, windows::Win32::System::TaskScheduler::TASK_TRIGGER_BOOT);
            let action: IExecAction = definition.Actions().unwrap().get_Item(1).unwrap().cast().unwrap();
            let (mut executable, mut args) = (BSTR::new(), BSTR::new());
            action.Path(&mut executable).unwrap();
            action.Arguments(&mut args).unwrap();
            assert_eq!(executable.to_string(), path.to_str().unwrap());
            assert_eq!(args.to_string(), WORKER);
        }
    }
}
