#pragma once
#include <windows.h>

// The mutex covers window creation as well as the window's lifetime. FindWindow
// alone permits two simultaneous launches to both become the main window.
class NearDeskMainInstance {
 public:
  explicit NearDeskMainInstance(bool enabled) {
    if (!enabled) { owner_ = true; return; }
    handle_ = CreateMutexW(nullptr, TRUE, L"Local\\NearDesk.MainWindow");
    if (!handle_) return;
    if (GetLastError() != ERROR_ALREADY_EXISTS) { owner_ = true; return; }
    DWORD result = WaitForSingleObject(handle_, 0);
    owner_ = result == WAIT_OBJECT_0 || result == WAIT_ABANDONED;
  }
  ~NearDeskMainInstance() {
    if (handle_) {
      if (owner_) ReleaseMutex(handle_);
      CloseHandle(handle_);
    }
  }
  bool owner() const { return owner_; }
  NearDeskMainInstance(const NearDeskMainInstance&) = delete;
  NearDeskMainInstance& operator=(const NearDeskMainInstance&) = delete;
 private:
  HANDLE handle_ = nullptr;
  bool owner_ = false;
};
