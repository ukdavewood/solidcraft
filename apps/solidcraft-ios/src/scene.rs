//! Minimal `UIWindowSceneDelegate` for iOS/iPadOS 27+ UIScene lifecycle enforcement.
//!
//! `winit` 0.30 creates its `WinitUIWindow` via `UIWindow::initWithFrame:` without adopting
//! `UIScene`, which triggers `EXC_BREAKPOINT` (`_UIApplicationEvaluateRuntimeIssueForNoSceneLifecycleAdoption`)
//! when built with the iOS 27 SDK. Registering `SolidCraftSceneDelegate` and attaching
//! `winit`'s window to the `UIWindowScene` satisfies UIKit without changing `winit`.
//!
//! Note: `UIApplication.windows` only lists windows already attached to a scene, so we also hook
//! `-[UIWindow makeKeyAndVisible]` to catch `WinitUIWindow` regardless of whether it is created
//! before or after `scene:willConnectToSession:options:`.
#![allow(unsafe_code)]

use std::ffi::CStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use objc2::ffi::{
    class_addMethod, class_addProtocol, class_getInstanceMethod, method_setImplementation, objc_allocateClassPair, objc_getProtocol,
    objc_registerClassPair,
};
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, msg_send};
use objc2_ui_kit::UIApplication;

static ACTIVE_SCENE: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
static PENDING_WINDOW: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
static SCENE_WINDOW: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_MAKE_KEY_AND_VISIBLE: OnceLock<Imp> = OnceLock::new();

extern "C-unwind" fn get_window(_this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    SCENE_WINDOW.load(Ordering::Acquire)
}

extern "C-unwind" fn set_window(_this: *mut AnyObject, _cmd: Sel, window: *mut AnyObject) {
    SCENE_WINDOW.store(window, Ordering::Release);
}

fn find_window_scene() -> *mut AnyObject {
    let scene = ACTIVE_SCENE.load(Ordering::Acquire);
    if !scene.is_null() {
        return scene;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return std::ptr::null_mut();
    };
    let app = UIApplication::sharedApplication(mtm);
    let scenes = app.connectedScenes();
    if let Some(ws_cls) = AnyClass::get(c"UIWindowScene") {
        for s in scenes {
            let ptr = &*s as *const _ as *mut AnyObject;
            let is_ws: bool = unsafe { msg_send![ptr, isKindOfClass: ws_cls] };
            if is_ws {
                return ptr;
            }
        }
    }
    std::ptr::null_mut()
}

fn attach_window(win: *mut AnyObject, scene: *mut AnyObject) {
    if win.is_null() || scene.is_null() {
        return;
    }
    unsafe {
        let current: *mut AnyObject = msg_send![win, windowScene];
        if current.is_null() {
            crate::note("scene: attaching window to UIWindowScene");
            let _: () = msg_send![win, setWindowScene: scene];
            let _: () = msg_send![win, setHidden: false];
        }
    }
}

extern "C-unwind" fn hooked_make_key_and_visible(this: *mut AnyObject, cmd: Sel) {
    if !this.is_null() {
        let scene = find_window_scene();
        if !scene.is_null() {
            attach_window(this, scene);
        } else {
            crate::note("scene: makeKeyAndVisible before scene connected, saving window");
            PENDING_WINDOW.store(this, Ordering::Release);
        }
    }
    if let Some(orig) = ORIG_MAKE_KEY_AND_VISIBLE.get() {
        let f: extern "C-unwind" fn(*mut AnyObject, Sel) = unsafe { std::mem::transmute(*orig) };
        f(this, cmd);
    }
}

extern "C-unwind" fn will_connect_to_session(
    _this: *mut AnyObject,
    _cmd: Sel,
    scene: *mut AnyObject,
    _session: *mut AnyObject,
    _options: *mut AnyObject,
) {
    crate::note("scene: willConnectToSession");
    if scene.is_null() {
        return;
    }
    if let Some(ws_cls) = AnyClass::get(c"UIWindowScene") {
        let is_ws: bool = unsafe { msg_send![scene, isKindOfClass: ws_cls] };
        if is_ws {
            let retained: *mut AnyObject = unsafe { msg_send![scene, retain] };
            let prev = ACTIVE_SCENE.swap(retained, Ordering::AcqRel);
            if !prev.is_null() {
                unsafe {
                    let _: () = msg_send![prev, release];
                }
            }
            let pending = PENDING_WINDOW.swap(std::ptr::null_mut(), Ordering::AcqRel);
            if !pending.is_null() {
                attach_window(pending, retained);
                unsafe {
                    let _: () = msg_send![pending, makeKeyAndVisible];
                }
            }
        }
    }
}

/// Register `SolidCraftSceneDelegate` and hook `UIWindow.makeKeyAndVisible` before `UIApplicationMain`.
pub fn register() {
    if let Some(ui_window_cls) = AnyClass::get(c"UIWindow") {
        if ORIG_MAKE_KEY_AND_VISIBLE.get().is_none() {
            unsafe {
                let m = class_getInstanceMethod((ui_window_cls as *const AnyClass).cast(), objc2::sel!(makeKeyAndVisible));
                if !m.is_null() {
                    let hook: extern "C-unwind" fn(*mut AnyObject, Sel) = hooked_make_key_and_visible;
                    let orig = method_setImplementation(m, std::mem::transmute(hook));
                    if let Some(orig) = orig {
                        let _ = ORIG_MAKE_KEY_AND_VISIBLE.set(orig);
                    }
                }
            }
        }
    }

    if AnyClass::get(c"SolidCraftSceneDelegate").is_some() {
        return;
    }
    let Some(superclass) = AnyClass::get(c"UIResponder") else {
        return;
    };
    let name: &CStr = c"SolidCraftSceneDelegate";
    let cls = unsafe { objc_allocateClassPair((superclass as *const AnyClass).cast(), name.as_ptr(), 0) };
    if cls.is_null() {
        return;
    }
    let types = c"v@:@@@";
    let imp: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject) = will_connect_to_session;
    let get_w: extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject = get_window;
    let set_w: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) = set_window;
    unsafe {
        for proto_name in [c"UISceneDelegate", c"UIWindowSceneDelegate"] {
            let proto = objc_getProtocol(proto_name.as_ptr());
            if !proto.is_null() {
                class_addProtocol(cls, proto);
            }
        }
        class_addMethod(cls, objc2::sel!(scene:willConnectToSession:options:), std::mem::transmute(imp), types.as_ptr());
        class_addMethod(cls, objc2::sel!(window), std::mem::transmute(get_w), c"@@:".as_ptr());
        class_addMethod(cls, objc2::sel!(setWindow:), std::mem::transmute(set_w), c"v@:@".as_ptr());
        objc_registerClassPair(cls);
    }
}

/// Ensure any pending `UIWindow` is attached to the active `UIWindowScene`.
pub fn attach_if_needed() {
    let scene = find_window_scene();
    if scene.is_null() {
        return;
    }
    let pending = PENDING_WINDOW.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !pending.is_null() {
        attach_window(pending, scene);
        unsafe {
            let _: () = msg_send![pending, makeKeyAndVisible];
        }
    }
}
