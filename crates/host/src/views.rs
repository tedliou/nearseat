//! 組成畫面的 AppKit 元件。

use objc2::{MainThreadMarker, rc::Retained, runtime::AnyObject, runtime::Sel};
use objc2_app_kit::{
    NSBox, NSBoxType, NSButton, NSColor, NSControlSize, NSControlStateValueOff,
    NSControlStateValueOn, NSFont, NSFontWeightMedium, NSFontWeightRegular, NSLayoutAttribute,
    NSLayoutConstraintOrientation, NSStackView, NSStackViewDistribution, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView,
};
use objc2_core_foundation::CGFloat;
use objc2_foundation::{NSArray, NSEdgeInsets, NSString};

/// 接收按鈕動作的物件。
pub type Target<'a> = &'a AnyObject;

pub fn title(mtm: MainThreadMarker, text: &str, size: CGFloat) -> Retained<NSTextField> {
    let label = text_field(mtm, text);
    label.setFont(Some(&NSFont::boldSystemFontOfSize(size)));
    label
}

pub fn body(mtm: MainThreadMarker, text: &str) -> Retained<NSTextField> {
    let label = text_field(mtm, text);
    label.setFont(Some(&NSFont::systemFontOfSize_weight(15.0, unsafe {
        NSFontWeightMedium
    })));
    label
}

pub fn secondary(mtm: MainThreadMarker, text: &str) -> Retained<NSTextField> {
    let label = text_field(mtm, text);
    label.setFont(Some(&NSFont::systemFontOfSize_weight(14.0, unsafe {
        NSFontWeightRegular
    })));
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label
}

/// 配對號碼，每個數字的寬度相同。
pub fn pin(mtm: MainThreadMarker, text: &str) -> Retained<NSTextField> {
    let label = text_field(mtm, text);
    label.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
        52.0,
        unsafe { NSFontWeightMedium },
    )));
    label
}

fn text_field(mtm: MainThreadMarker, text: &str) -> Retained<NSTextField> {
    NSTextField::labelWithString(&NSString::from_str(text), mtm)
}

pub fn button(
    mtm: MainThreadMarker,
    text: &str,
    target: Target,
    action: Sel,
) -> Retained<NSButton> {
    let button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(text),
            Some(target),
            Some(action),
            mtm,
        )
    };
    button.setControlSize(NSControlSize::Large);
    button
}

/// 沒有邊框的文字按鈕。
pub fn link(mtm: MainThreadMarker, text: &str, target: Target, action: Sel) -> Retained<NSButton> {
    let button = button(mtm, text, target, action);
    button.setBordered(false);
    button
}

/// 文字在左、核取方塊在右的一列。
pub fn checkbox(
    mtm: MainThreadMarker,
    text: &str,
    checked: bool,
    target: Target,
    action: Sel,
) -> Retained<NSStackView> {
    let checkbox = unsafe {
        NSButton::checkboxWithTitle_target_action(&NSString::new(), Some(target), Some(action), mtm)
    };
    checkbox.setState(if checked {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    // 方塊本身沒有文字，另外提供名稱給輔助使用功能。
    objc2_app_kit::NSAccessibility::setAccessibilityLabel(
        &*checkbox,
        Some(&NSString::from_str(text)),
    );
    row(mtm, &body(mtm, text), &checkbox)
}

/// 左右兩端對齊的一列。
pub fn row(mtm: MainThreadMarker, left: &NSView, right: &NSView) -> Retained<NSStackView> {
    let stack = stack(
        mtm,
        &[left, right],
        NSUserInterfaceLayoutOrientation::Horizontal,
    );
    stack.setDistribution(NSStackViewDistribution::EqualSpacing);
    stack.setAlignment(NSLayoutAttribute::CenterY);
    stack
}

pub fn separator(mtm: MainThreadMarker) -> Retained<NSBox> {
    let line = NSBox::new(mtm);
    line.setBoxType(NSBoxType::Separator);
    line
}

/// 由上往下排列，靠左對齊。
pub fn column(mtm: MainThreadMarker, views: &[&NSView], spacing: CGFloat) -> Retained<NSStackView> {
    let stack = stack(mtm, views, NSUserInterfaceLayoutOrientation::Vertical);
    stack.setAlignment(NSLayoutAttribute::Leading);
    stack.setSpacing(spacing);
    stack
}

/// 固定寬度的版面，寬度包含四周的留白。`stretched` 的元件會填滿整列。
pub fn page(content: &NSStackView, width: CGFloat, padding: CGFloat, stretched: &[&NSView]) {
    content.setEdgeInsets(NSEdgeInsets {
        top: padding,
        left: padding,
        bottom: padding,
        right: padding,
    });
    content.setTranslatesAutoresizingMaskIntoConstraints(false);
    content
        .widthAnchor()
        .constraintEqualToConstant(width)
        .setActive(true);
    for view in stretched {
        view.widthAnchor()
            .constraintEqualToConstant(width - padding * 2.0)
            .setActive(true);
    }
}

fn stack(
    mtm: MainThreadMarker,
    views: &[&NSView],
    orientation: NSUserInterfaceLayoutOrientation,
) -> Retained<NSStackView> {
    let stack = NSStackView::stackViewWithViews(&NSArray::from_slice(views), mtm);
    stack.setOrientation(orientation);
    // 要低於文字抗壓縮的 750，否則巢狀的文字會被壓扁。
    stack.setHuggingPriority_forOrientation(700.0, NSLayoutConstraintOrientation::Vertical);
    stack
}
