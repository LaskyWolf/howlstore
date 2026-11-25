import QtQuick

// Qt Quick chooses an item's colour group (focused or unfocused) when the item is created, and never again when its
// window gains or loses focus. This copies the system's colours for the window's current state into both groups, so
// every item follows the title bar. The accent keeps its focused colour, as before.
QtObject {
    id: follow
    required property var window
    readonly property list<string> roles: ["window", "windowText", "base", "alternateBase", "button", "buttonText", "text",
        "placeholderText", "light", "midlight", "mid", "dark", "shadow"]
    readonly property SystemPalette system: SystemPalette {
        colorGroup: follow.window.active ? SystemPalette.Active : SystemPalette.Inactive
        onPaletteChanged: follow.apply()  // Also when the colour scheme changes
    }

    function apply() {
        for (const group of [window.palette.active, window.palette.inactive])
            for (const role of roles) group[role] = system[role]
    }
    Component.onCompleted: apply()
}
