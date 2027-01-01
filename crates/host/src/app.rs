//! 選單列 App。平常只有選單列圖示，需要配對或權限時才顯示視窗。

use std::{
    cell::{Cell, OnceCell, RefCell},
    sync::Arc,
    thread,
};

use anyhow::{Context, Result};
use dispatch2::DispatchQueue;
use nearseat_protocol::identity::Fingerprint;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSAlert, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSBackingStoreType, NSButton, NSFloatingWindowLevel, NSImage, NSPopover, NSPopoverBehavior,
    NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSView, NSViewController, NSWindow,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSRectEdge, NSString, NSTimer, NSUserDefaults,
    ns_string,
};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

use crate::{
    advertise::computer_name,
    permissions::{self, Granted, Permission},
    server::{Event, Host},
    views::{self, Target},
};

/// 使用者關閉「允許連線」時才會寫入。
const PAUSED_KEY: &str = "ConnectionsPaused";
/// 隔多久檢查一次公告與電源。
const CHECK_SECONDS: u32 = 5;

thread_local! {
    /// 只在主執行緒使用，讓背景事件可以找到介面。
    static APP: OnceCell<Retained<App>> = const { OnceCell::new() };
}

struct Ivars {
    host: Arc<Host>,
    status_item: Retained<NSStatusItem>,
    popover: Retained<NSPopover>,
    /// 選單裡已配對的電腦，按鈕的 tag 是索引。
    listed: RefCell<Vec<Fingerprint>>,
    pairing: RefCell<Option<Retained<NSWindow>>>,
    permissions: RefCell<Option<PermissionWindow>>,
    /// 啟動後經過的秒數。
    ticks: Cell<u32>,
}

struct PermissionWindow {
    window: Retained<NSWindow>,
    /// 上次顯示的狀態，改變時才重新繪製。
    granted: Granted,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NearseatApp"]
    #[ivars = Ivars]
    struct App;

    unsafe impl NSObjectProtocol for App {}

    unsafe impl NSApplicationDelegate for App {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            self.launch();
        }
    }

    impl App {
        #[unsafe(method(togglePopover:))]
        fn toggle_popover(&self, _sender: &AnyObject) {
            let popover = &self.ivars().popover;
            if popover.isShown() {
                popover.close();
                return;
            }
            self.refresh_popover();
            if let Some(button) = self.ivars().status_item.button(self.mtm()) {
                popover.showRelativeToRect_ofView_preferredEdge(
                    button.bounds(),
                    &button,
                    NSRectEdge::MinY,
                );
                // 選單列 App 平常不在前景，要啟用後才能在點按其他地方時自動關閉。
                NSApplication::sharedApplication(self.mtm()).activate();
            }
        }

        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            let ticks = self.ivars().ticks.get() + 1;
            self.ivars().ticks.set(ticks);
            // 每次查詢都要啟動一個程序，不必太頻繁。
            if ticks.is_multiple_of(2) {
                self.refresh_permissions();
            }
            if ticks.is_multiple_of(CHECK_SECONDS) {
                let host = &self.ivars().host;
                for result in [host.retry_advertisement(), host.refresh_keep_awake()] {
                    if let Err(error) = result {
                        eprintln!("{error:#}");
                    }
                }
            }
        }

        #[unsafe(method(disconnect:))]
        fn disconnect(&self, _sender: &AnyObject) {
            self.ivars().host.disconnect();
        }

        #[unsafe(method(toggleAllowed:))]
        fn toggle_allowed(&self, _sender: &AnyObject) {
            let host = &self.ivars().host;
            let allowed = !host.is_allowed();
            self.report(host.set_allowed(allowed));
            NSUserDefaults::standardUserDefaults()
                .setBool_forKey(!host.is_allowed(), &NSString::from_str(PAUSED_KEY));
            self.refresh_popover();
        }

        #[unsafe(method(toggleLogin:))]
        fn toggle_login(&self, _sender: &AnyObject) {
            let service = unsafe { SMAppService::mainAppService() };
            let result = unsafe {
                if opens_at_login() {
                    service.unregisterAndReturnError()
                } else {
                    service.registerAndReturnError()
                }
            };
            self.report(result.map_err(|error| {
                anyhow::anyhow!("無法更改登入時自動打開：{}", error.localizedDescription())
            }));
            self.refresh_popover();
        }

        #[unsafe(method(forgetPeer:))]
        fn forget_peer(&self, sender: &NSButton) {
            let peer = self.ivars().listed.borrow().get(sender.tag() as usize).copied();
            if let Some(peer) = peer {
                self.report(self.ivars().host.forget(peer));
            }
        }

        #[unsafe(method(rejectPairing:))]
        fn reject_pairing(&self, _sender: &AnyObject) {
            self.ivars().host.reject_pairing();
        }

        #[unsafe(method(requestPermission:))]
        fn request_permission(&self, sender: &NSButton) {
            if let Some(permission) = Permission::ALL.get(sender.tag() as usize) {
                permission.request();
            }
        }

        #[unsafe(method(showPermissions:))]
        fn show_permissions(&self, _sender: &AnyObject) {
            self.ivars().popover.close();
            self.open_permissions();
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: &AnyObject) {
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }
);

/// 啟動 App，直到使用者結束。
pub fn run(bitrate: u32) -> Result<()> {
    let mtm = MainThreadMarker::new().context("必須從主執行緒啟動")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let host = Host::new(computer_name(), bitrate, |event| {
        DispatchQueue::main().exec_async(move || {
            APP.with(|app| {
                if let Some(app) = app.get() {
                    app.handle(event);
                }
            });
        });
    })?;

    let delegate = App::new(mtm, host);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    APP.with(|slot| slot.set(delegate)).ok();
    app.run();
    Ok(())
}

impl App {
    fn new(mtm: MainThreadMarker, host: Arc<Host>) -> Retained<Self> {
        let status_item =
            NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let popover = NSPopover::new(mtm);
        popover.setBehavior(NSPopoverBehavior::Transient);
        let this = Self::alloc(mtm).set_ivars(Ivars {
            host,
            status_item,
            popover,
            listed: RefCell::default(),
            pairing: RefCell::default(),
            permissions: RefCell::default(),
            ticks: Cell::new(0),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn target(&self) -> Target<'_> {
        self
    }

    fn launch(&self) {
        let mtm = self.mtm();
        if let Some(button) = self.ivars().status_item.button(mtm) {
            let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                ns_string!("display"),
                Some(ns_string!("Nearseat")),
            );
            button.setImage(image.as_deref());
            unsafe {
                button.setTarget(Some(self.target()));
                button.setAction(Some(sel!(togglePopover:)));
            }
        }
        unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                1.0,
                self.target(),
                sel!(tick:),
                None,
                true,
            );
        }

        let host = self.ivars().host.clone();
        thread::spawn({
            let host = host.clone();
            move || {
                if let Err(error) = host.run() {
                    DispatchQueue::main().exec_async(move || {
                        APP.with(|app| app.get().map(|app| app.report(Err(error))));
                    });
                }
            }
        });
        let paused =
            NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str(PAUSED_KEY));
        if !paused {
            self.report(host.set_allowed(true));
        }
        if permissions::granted() != [true; 3] {
            self.open_permissions();
        }
    }

    fn handle(&self, event: Event) {
        match event {
            Event::PairingStarted { name, pin } => self.open_pairing(&name, &pin),
            Event::PairingEnded => {
                if let Some(window) = self.ivars().pairing.take() {
                    window.close();
                }
            }
            Event::Changed => {
                if self.ivars().popover.isShown() {
                    self.refresh_popover();
                }
            }
        }
    }

    fn report(&self, result: Result<()>) {
        if let Err(error) = result {
            let alert = NSAlert::new(self.mtm());
            alert.setMessageText(&NSString::from_str("Nearseat 發生問題"));
            alert.setInformativeText(&NSString::from_str(&format!("{error:#}")));
            NSApplication::sharedApplication(self.mtm()).activate();
            alert.runModal();
        }
    }

    fn refresh_popover(&self) {
        let mtm = self.mtm();
        let host = &self.ivars().host;
        let target = self.target();
        let mut rows: Vec<Retained<NSView>> = Vec::new();
        let mut stretched: Vec<Retained<NSView>> = Vec::new();

        let status = host.status();
        let (title, subtitle) = match &status {
            Some(status) => (
                format!("{} 正在操作", status.name),
                match status.started.elapsed().as_secs() / 60 {
                    0 => "剛剛連線".into(),
                    minutes @ 1..60 => format!("已連線 {minutes} 分鐘"),
                    minutes => format!("已連線 {} 小時 {} 分鐘", minutes / 60, minutes % 60),
                },
            ),
            None if host.is_allowed() => (
                "等待連線".into(),
                "在 Windows 打開 Nearseat 就能連線".into(),
            ),
            None => ("已暫停連線".into(), "打開「允許連線」後才能連線".into()),
        };
        rows.push(into_view(views::title(mtm, &title, 18.0)));
        rows.push(into_view(views::secondary(mtm, &subtitle)));
        if status.is_some() {
            rows.push(into_view(views::button(
                mtm,
                "中斷連線",
                target,
                sel!(disconnect:),
            )));
        }
        if permissions::granted() != [true; 3] {
            let action = sel!(showPermissions:);
            rows.push(into_view(views::button(
                mtm,
                "允許需要的權限",
                target,
                action,
            )));
        }

        let separator = |rows: &mut Vec<_>, stretched: &mut Vec<_>| {
            let line: Retained<NSView> = into_view(views::separator(mtm));
            stretched.push(line.clone());
            rows.push(line);
        };
        separator(&mut rows, &mut stretched);
        for (text, checked, action) in [
            ("允許連線", host.is_allowed(), sel!(toggleAllowed:)),
            ("登入時自動打開", opens_at_login(), sel!(toggleLogin:)),
        ] {
            let row = into_view(views::checkbox(mtm, text, checked, target, action));
            stretched.push(row.clone());
            rows.push(row);
        }

        let peers = host.peers();
        if !peers.is_empty() {
            separator(&mut rows, &mut stretched);
            rows.push(into_view(views::secondary(mtm, "已配對的電腦")));
        }
        for (index, peer) in peers.iter().enumerate() {
            let remove = views::link(mtm, "移除", target, sel!(forgetPeer:));
            remove.setTag(index as isize);
            remove.setContentTintColor(Some(&objc2_app_kit::NSColor::systemRedColor()));
            let row = into_view(views::row(mtm, &views::body(mtm, &peer.name), &remove));
            stretched.push(row.clone());
            rows.push(row);
        }
        *self.ivars().listed.borrow_mut() = peers.iter().map(|peer| peer.fingerprint).collect();

        separator(&mut rows, &mut stretched);
        rows.push(into_view(views::link(
            mtm,
            "結束 Nearseat",
            target,
            sel!(quit:),
        )));

        let content = views::column(mtm, &borrow(&rows), 10.0);
        views::page(&content, 340.0, 20.0, &borrow(&stretched));
        let controller = NSViewController::new(mtm);
        controller.setView(&content);
        self.ivars()
            .popover
            .setContentViewController(Some(&controller));
    }

    fn open_pairing(&self, name: &str, pin: &str) {
        let mtm = self.mtm();
        let (first, last) = pin.split_at(pin.len() / 2);
        let content = views::column(
            mtm,
            &[
                &views::title(mtm, &format!("{name} 想要連線"), 20.0),
                &views::secondary(mtm, "在 Windows 輸入這組號碼。"),
                &views::pin(mtm, &format!("{first} {last}")),
                &views::button(mtm, "拒絕", self.target(), sel!(rejectPairing:)),
            ],
            14.0,
        );
        content.setAlignment(objc2_app_kit::NSLayoutAttribute::CenterX);
        views::page(&content, 480.0, 40.0, &[]);
        let window = self.window(&content);
        window.setLevel(NSFloatingWindowLevel);
        if let Some(previous) = self.ivars().pairing.replace(Some(window)) {
            previous.close();
        }
    }

    fn open_permissions(&self) {
        let granted = permissions::granted();
        let content = self.permission_content(granted);
        let window = self.window(&content);
        let shown = PermissionWindow { window, granted };
        if let Some(previous) = self.ivars().permissions.replace(Some(shown)) {
            previous.window.close();
        }
    }

    /// 使用者在系統設定允許後，更新視窗。全部允許時重新打開 Nearseat。
    fn refresh_permissions(&self) {
        let mut shown = self.ivars().permissions.borrow_mut();
        let Some(current) = shown.as_mut() else {
            return;
        };
        if !current.window.isVisible() {
            *shown = None;
            return;
        }
        let granted = match permissions::latest() {
            Ok(granted) => granted,
            Err(error) => return eprintln!("{error:#}"),
        };
        if granted == [true; 3] {
            current.window.close();
            *shown = None;
            drop(shown);
            // 執行中的程序還是舊的狀態時，要重新打開才會生效。
            if permissions::granted() != [true; 3] {
                self.reopen();
            }
        } else if granted != current.granted {
            current.granted = granted;
            let content = self.permission_content(granted);
            current.window.setContentView(Some(&content));
        }
    }

    fn reopen(&self) {
        match permissions::reopen() {
            Ok(()) => NSApplication::sharedApplication(self.mtm()).terminate(None),
            Err(error) => self.report(Err(error)),
        }
    }

    fn permission_content(&self, granted: Granted) -> Retained<objc2_app_kit::NSStackView> {
        let mtm = self.mtm();
        let mut rows = vec![
            into_view(views::title(mtm, "允許 Nearseat 操作這台 Mac", 28.0)),
            into_view(views::secondary(mtm, "在「系統設定」打開下面的權限。")),
            into_view(views::secondary(
                mtm,
                "如果 macOS 詢問是否接受傳入的網路連線，請選「允許」。",
            )),
        ];
        let mut stretched = Vec::new();
        for (index, (permission, granted)) in Permission::ALL.iter().zip(granted).enumerate() {
            // 「區域網路」通常在第一次詢問時就已經允許，只有被拒絕時才需要處理。
            if *permission == Permission::LocalNetwork && granted {
                continue;
            }
            let line = into_view(views::separator(mtm));
            let text = views::column(
                mtm,
                &[
                    &views::body(mtm, permission.title()),
                    &views::secondary(mtm, permission.purpose()),
                ],
                2.0,
            );
            let state: Retained<NSView> = if granted {
                into_view(views::body(mtm, "已允許"))
            } else {
                let button =
                    views::button(mtm, "打開系統設定", self.target(), sel!(requestPermission:));
                button.setTag(index as isize);
                into_view(button)
            };
            let row = into_view(views::row(mtm, &text, &state));
            stretched.extend([line.clone(), row.clone()]);
            rows.extend([line, row]);
        }
        let content = views::column(mtm, &borrow(&rows), 14.0);
        views::page(&content, 640.0, 48.0, &borrow(&stretched));
        content
    }

    fn window(&self, content: &NSView) -> Retained<NSWindow> {
        let mtm = self.mtm();
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                CGRect {
                    origin: CGPoint::default(),
                    size: CGSize {
                        width: 480.0,
                        height: 320.0,
                    },
                },
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // 由 Rust 管理生命週期，關閉時不能另外釋放。
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("Nearseat"));
        window.setContentView(Some(content));
        window.setContentSize(content.fittingSize());
        window.center();
        NSApplication::sharedApplication(mtm).activate();
        window.makeKeyAndOrderFront(None);
        // 系統可能不讓背景 App 取得焦點，至少要看得到視窗。
        window.orderFrontRegardless();
        window
    }
}

fn opens_at_login() -> bool {
    unsafe { SMAppService::mainAppService().status() == SMAppServiceStatus::Enabled }
}

fn into_view<T>(view: Retained<T>) -> Retained<NSView>
where
    T: objc2::Message + AsRef<NSView>,
{
    let view: &NSView = (*view).as_ref();
    objc2::Message::retain(view)
}

fn borrow(views: &[Retained<NSView>]) -> Vec<&NSView> {
    views.iter().map(|view| &**view).collect()
}
