import QtQuick

// The background of a search field. `joined`: the suggestions open out of its bottom edge and draw the outline of both.
Rectangle {
    property bool joined: false
    readonly property bool focused: parent?.activeFocus ?? false
    implicitHeight: 38
    radius: 8
    bottomLeftRadius: joined ? 0 : radius
    bottomRightRadius: joined ? 0 : radius
    color: palette.base
    border.width: joined ? 0 : focused ? 2 : 1
    border.color: focused ? palette.highlight : Qt.alpha(palette.windowText, 0.15)
}
