#include <flutter/dart_project.h>
#include <flutter/flutter_view_controller.h>
#include <tchar.h>
#include <uni_links_desktop/uni_links_desktop_plugin.h>
#include <windows.h>

#include <algorithm>
#include <iostream>

#include "win32_desktop.h"
#include "flutter_window.h"
#include "utils.h"
#include "single_instance.h"

typedef char** (*FUNC_RUSTDESK_CORE_MAIN)(int*);
typedef void (*FUNC_RUSTDESK_FREE_ARGS)( char**, int);
typedef int (*FUNC_RUSTDESK_GET_APP_NAME)(wchar_t*, int);
typedef int (*FUNC_RUSTDESK_IS_DISABLE_INSTALLATION)();
/// Note: `--server`, `--service` are already handled in [core_main.rs].
const std::vector<std::string> parameters_white_list = {"--install"};

const wchar_t* getWindowClassName();

int APIENTRY wWinMain(_In_ HINSTANCE instance, _In_opt_ HINSTANCE prev,
                      _In_ wchar_t *command_line, _In_ int show_command)
{
  HINSTANCE hInstance = LoadLibraryA("neardesk.dll");
  if (!hInstance)
  {
    std::cout << "Failed to load neardesk.dll." << std::endl;
    return EXIT_FAILURE;
  }
  FUNC_RUSTDESK_CORE_MAIN rustdesk_core_main =
      (FUNC_RUSTDESK_CORE_MAIN)GetProcAddress(hInstance, "rustdesk_core_main_args");
  if (!rustdesk_core_main)
  {
    std::cout << "Failed to get rustdesk_core_main." << std::endl;
    return EXIT_FAILURE;
  }
  FUNC_RUSTDESK_FREE_ARGS free_c_args =
      (FUNC_RUSTDESK_FREE_ARGS)GetProcAddress(hInstance, "free_c_args");
  if (!free_c_args)
  {
    std::cout << "Failed to get free_c_args." << std::endl;
    return EXIT_FAILURE;
  }
  std::vector<std::string> command_line_arguments =
      GetCommandLineArguments();
  // Remove possible trailing whitespace from command line arguments
  for (auto& argument : command_line_arguments) {
    argument.erase(argument.find_last_not_of(" \n\r\t"));
  }

  if (!command_line_arguments.empty() &&
      (command_line_arguments.front() == "--connect" || command_line_arguments.front() == "--terminal" ||
       command_line_arguments.front() == "--file-transfer")) {
    const HANDLE output = GetStdHandle(STD_OUTPUT_HANDLE);
    if (!output || output == INVALID_HANDLE_VALUE) AttachConsole(ATTACH_PARENT_PROCESS);
  }
  int args_len = 0;
  char** c_args = rustdesk_core_main(&args_len);
  if (!c_args)
  {
    std::string args_str = "";
    for (const auto& argument : command_line_arguments) {
      args_str += (argument + " ");
    }
    // std::cout << "RustDesk [" << args_str << "], core returns false, exiting without launching Flutter app." << std::endl;
    return EXIT_SUCCESS;
  }
  std::vector<std::string> rust_args(c_args, c_args + args_len);
  free_c_args(c_args, args_len);
  if (command_line_arguments == std::vector<std::string>{"--sync-worker"}) {
    const HRESULT com = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    if (FAILED(com)) return EXIT_FAILURE;
    int status = EXIT_FAILURE;
    {
      flutter::DartProject project(L"data");
      project.set_dart_entrypoint_arguments(std::move(command_line_arguments));
      flutter::FlutterEngine engine(project);
      if (engine.Run()) {
        MSG message{};
        BOOL result;
        while ((result = GetMessageW(&message, nullptr, 0, 0)) > 0) {
          TranslateMessage(&message);
          DispatchMessageW(&message);
        }
        if (result == 0) status = EXIT_SUCCESS;
      }
    }
    CoUninitialize();
    return status;
  }
  std::string launch_id, launch_uri;
  if (rust_args.size() == 3 && rust_args[0] == "--neardesk-window-launch") {
    launch_id = rust_args[1];
    launch_uri = rust_args[2];
    command_line_arguments = {launch_uri};
    rust_args.clear();
  }
  auto fail_launch = [&]() {
    if (!launch_id.empty()) {
      using ReportFailure = void (*)(const char*);
      auto report = reinterpret_cast<ReportFailure>(GetProcAddress(hInstance, "neardesk_window_launch_failed"));
      if (report) report(launch_id.c_str());
    }
    return EXIT_FAILURE;
  };
  auto dispatch = [&](HWND window) {
    if (launch_uri.empty()) {
      DispatchToUniLinksDesktop(window);
      return true;
    }
    // The plugin's default helper sends only argv[1]. The tracked URI also contains the target and request ID.
    COPYDATASTRUCT data{};
    data.dwData = UNI_LINKS_DESKTOP_MSG_ID;
    data.cbData = static_cast<DWORD>(launch_uri.size() + 1);
    data.lpData = const_cast<char*>(launch_uri.c_str());
    DWORD_PTR result = 0;
    return SendMessageTimeoutW(window, WM_COPYDATA, 0, reinterpret_cast<LPARAM>(&data),
                               SMTO_ABORTIFHUNG | SMTO_BLOCK, 5000, &result) != 0;
  };
  FUNC_RUSTDESK_IS_DISABLE_INSTALLATION rustdesk_is_disable_installation =
      (FUNC_RUSTDESK_IS_DISABLE_INSTALLATION)GetProcAddress(hInstance, "rustdesk_is_disable_installation");
  bool is_disable_installation =
      rustdesk_is_disable_installation && rustdesk_is_disable_installation() != 0;
  const auto installParam = std::string("--install");
  // Flutter reads the original process command line, not only rust_args, so
  // remove the `--install` injected by the portable wrapper here as well. This
  // also lets `no-install.exe` continue as a portable app when installation is
  // disabled. See: https://github.com/rustdesk/rustdesk-server-pro/issues/991#issuecomment-4978376890
  if (is_disable_installation) {
    command_line_arguments.erase(
        std::remove(command_line_arguments.begin(),
                    command_line_arguments.end(),
                    installParam),
        command_line_arguments.end());
  }

  std::wstring app_name = L"RustDesk";
  FUNC_RUSTDESK_GET_APP_NAME get_rustdesk_app_name = (FUNC_RUSTDESK_GET_APP_NAME)GetProcAddress(hInstance, "get_rustdesk_app_name");
  if (get_rustdesk_app_name) {
    wchar_t app_name_buffer[512] = {0};
    if (get_rustdesk_app_name(app_name_buffer, 512) == 0) {
      app_name = std::wstring(app_name_buffer);
    }
  }

  // Display branding must not change the service, configuration or singleton identity.
  const std::wstring display_name = app_name == L"NearDesk" ? L"NearDesk MCP" : app_name;
  bool singleton = app_name == L"NearDesk";
  for (const auto& parameter : parameters_white_list) {
    if (std::find(command_line_arguments.begin(), command_line_arguments.end(), parameter)
        != command_line_arguments.end()) singleton = false;
  }
  NearDeskMainInstance main_instance(singleton);
  if (!main_instance.owner()) {
    for (int attempt = 0; attempt < 100; ++attempt) {
      HWND existing = ::FindWindowW(getWindowClassName(), display_name.c_str());
      if (existing) {
        if (!command_line_arguments.empty()) return dispatch(existing) ? EXIT_SUCCESS : EXIT_FAILURE;
        ::ShowWindow(existing, SW_NORMAL);
        ::SetForegroundWindow(existing);
        return EXIT_SUCCESS;
      }
      Sleep(50);
    }
    return fail_launch();
  }

  // Uri links dispatch
  HWND hwnd = ::FindWindowW(getWindowClassName(), display_name.c_str());
  if (hwnd != NULL) {
    // Allow multiple flutter instances when being executed by parameters
    // contained in whitelists.
    bool allow_multiple_instances = false;
    for (auto& whitelist_param : parameters_white_list) {
      allow_multiple_instances =
          allow_multiple_instances ||
          std::find(command_line_arguments.begin(),
                    command_line_arguments.end(),
                    whitelist_param) != command_line_arguments.end();
    }
    if (!allow_multiple_instances) {
      if (!command_line_arguments.empty()) {
        // Dispatch command line arguments
        const bool sent = dispatch(hwnd);
        if (!launch_id.empty()) return sent ? EXIT_SUCCESS : EXIT_FAILURE;
      } else {
        // Not called with arguments, or just open the app shortcut on desktop.
        // So we just show the main window instead.
        ::ShowWindow(hwnd, SW_NORMAL);
        ::SetForegroundWindow(hwnd);
      }
      return EXIT_FAILURE;
    }
  }

  // Attach to console when present (e.g., 'flutter run') or create a
  // new console when running with a debugger.
  if (!::AttachConsole(ATTACH_PARENT_PROCESS) && ::IsDebuggerPresent())
  {
    CreateAndAttachConsole();
  }

  // Initialize COM, so that it is available for use in the library and/or
  // plugins.
  ::CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);

  flutter::DartProject project(L"data");
  bool is_install_page = false;
  if (!command_line_arguments.empty() && command_line_arguments.front().compare(0, installParam.size(), installParam.c_str()) == 0) {
    is_install_page = true;
  }

  command_line_arguments.insert(command_line_arguments.end(), rust_args.begin(), rust_args.end());
  project.set_dart_entrypoint_arguments(std::move(command_line_arguments));

  FlutterWindow window(project);

  // Get primary monitor's work area.
  Win32Window::Point workarea_origin(0, 0);
  Win32Window::Size workarea_size(0, 0);

  Win32Desktop::GetWorkArea(workarea_origin, workarea_size);

  // Compute window bounds for default main window position: (10, 10) x(800, 600)
  Win32Window::Point relative_origin(10, 10);

  Win32Window::Point origin(workarea_origin.x + relative_origin.x, workarea_origin.y + relative_origin.y);
  Win32Window::Size size(800u, 600u);

  // Fit the window to the monitor's work area.
  Win32Desktop::FitToWorkArea(origin, size);

  std::wstring window_title;
  if (is_install_page) {
    window_title = display_name + L" - Install";
  } else {
    window_title = display_name;
  }
  if (!window.CreateAndShow(window_title, origin, size, true)) {
      return fail_launch();
  }
  window.SetQuitOnClose(true);

  ::MSG msg;
  while (::GetMessage(&msg, nullptr, 0, 0))
  {
    ::TranslateMessage(&msg);
    ::DispatchMessage(&msg);
  }

  ::CoUninitialize();
  return EXIT_SUCCESS;
}
