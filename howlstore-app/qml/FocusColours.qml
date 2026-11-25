import QtQuick

// Qt Quick chooses an item's colour group (focused or unfocused) when the item is created, and never again when its
// window gains or loses focus. This copies the system's colours for the window's current state into both groups, so
// every item follows the title bar. The accent keeps its focused colour, as before.
QtObject {
    id: follow
    required property var window
    // Not window.active: Qt counts a window and its dialogs as one, so both stay active while either has the keyboard.
    // Only the window that has the keyboard has an item with active focus, as the title bars show.
    readonly property bool focused: window.activeFocusItem !== null
    readonly property list<string> roles: ["window", "windowText", "base", "alternateBase", "button", "buttonText", "text",
        "placeholderText", "light", "midlight", "mid", "dark", "shadow"]
    readonly property SystemPalette system: SystemPalette {
        colorGroup: follow.focused ? SystemPalette.Active : SystemPalette.Inactive
        onPaletteChanged: follow.apply()  // Also when the colour scheme changes
    }
    // Each write to the window's palette recolours every item in it; this one is attached to nothing, so the colours
    // are gathered here and the window gets them in two writes
    readonly property Palette staged: Palette {}

    function apply() {
        staged.active = window.palette.active  // Keeps the accent and the roles SystemPalette lacks
        for (const role of roles) staged.active[role] = system[role]
        window.palette.active = staged.active
        window.palette.inactive = staged.active
    }
    Component.onCompleted: apply()
}
