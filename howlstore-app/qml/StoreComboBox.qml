import QtQuick
import QtQuick.Controls
import QtQuick.Templates as T

// A drop-down whose button grows into its list. The open list starts exactly over the button and repeats its face, so
// both are one shape. Drawn here from the unstyled control: the Plasma style paints its own button, which cannot grow.
T.ComboBox {
    id: box
    property bool growLeft: false    // Keeps its right edge when the list is wider than the button
    property string iconName: ""
    readonly property real motion: typeof catalog === "undefined" ? 1 : catalog.animationFactor()  // KDE's animation speed
    FontMetrics { id: metrics; font.family: box.font.family; font.pointSize: box.font.pointSize; font.bold: true }
    readonly property real widest: {
        let width = 0
        for (let i = 0; i < count; ++i) width = Math.max(width, metrics.advanceWidth(textAt(i)))
        return Math.ceil(width)
    }
    // As wide as its list, so it opens straight down; with growLeft only as wide as its face
    implicitWidth: growLeft ? Math.ceil(metrics.advanceWidth(displayText)) + (iconName !== "" ? 24 : 0) + 52 : widest + 60
    implicitHeight: 32
    hoverEnabled: true
    wheelEnabled: true
    focusPolicy: Qt.StrongFocus
    HoverHandler { cursorShape: box.enabled ? Qt.PointingHandCursor : Qt.ArrowCursor }

    component Face: Item {
        property real turn: 0  // 1: the arrow points up
        AppIcon { id: picture; visible: box.iconName !== ""; icon: box.iconName; x: 14; width: 16; height: 16; anchors.verticalCenter: parent.verticalCenter }
        Label {
            anchors { left: parent.left; right: arrow.left; verticalCenter: parent.verticalCenter; leftMargin: picture.visible ? 38 : 14; rightMargin: 6 }
            text: box.displayText
            textFormat: Text.PlainText
            color: box.palette.buttonText
            elide: Text.ElideRight
        }
        Lucide {
            id: arrow
            visible: box.enabled
            name: "chevron-down"
            color: box.palette.buttonText
            width: 16; height: 16
            rotation: 180 * parent.turn
            anchors { right: parent.right; rightMargin: 14; verticalCenter: parent.verticalCenter }
        }
    }

    background: Rectangle {
        radius: 8
        color: box.hovered && box.enabled && !box.popup.visible ? Qt.tint(box.palette.button, Qt.alpha(box.palette.windowText, 0.06)) : box.palette.button
        border.width: box.activeFocus ? 2 : 1
        border.color: box.activeFocus ? box.palette.highlight : Qt.alpha(box.palette.windowText, 0.15)
        Face { anchors.fill: parent }
    }
    contentItem: Item {}
    indicator: null
    delegate: PopupRow {
        required property int index
        width: box.popup.fullWidth - 10
        text: box.textAt(index)
        current: box.currentIndex === index
        highlighted: box.highlightedIndex === index
    }
    popup: Popup {
        id: list
        property real grow: 0  // 0: exactly the button, 1: the whole list
        property real room: 340
        readonly property real fullWidth: Math.max(box.width, box.widest + 60)
        readonly property real rowsHeight: Math.min(rows.contentHeight, room)
        x: box.growLeft ? box.width - width : 0
        y: 0
        width: box.width + (fullWidth - box.width) * grow
        height: box.height + (rowsHeight + 10) * grow
        padding: 0
        onAboutToShow: room = Math.max(102, Math.min(340, box.Window.height - box.mapToItem(null, 0, box.height).y - 18))  // Stays inside the window
        enter: Transition { NumberAnimation { target: list; property: "grow"; from: 0; to: 1; duration: 220 * box.motion; easing.type: Easing.OutCubic } }
        exit: Transition { NumberAnimation { target: list; property: "grow"; to: 0; duration: 150 * box.motion; easing.type: Easing.OutCubic } }
        background: Rectangle {
            radius: 8
            color: box.palette.button
            border.width: 2
            border.color: box.palette.highlight
        }
        contentItem: Item {
            clip: true
            Face {
                anchors.right: box.growLeft ? parent.right : undefined
                width: box.width
                height: box.height
                turn: list.grow
            }
            MouseArea { width: parent.width; height: box.height; cursorShape: Qt.PointingHandCursor; onClicked: list.close() }
            ListView {
                id: rows
                x: (box.growLeft ? parent.width - list.fullWidth : 0) + 5
                y: box.height + 4
                width: list.fullWidth - 10
                height: list.rowsHeight
                clip: true
                boundsBehavior: Flickable.StopAtBounds
                model: list.visible ? box.delegateModel : null
                currentIndex: box.highlightedIndex
            }
        }
    }
}
