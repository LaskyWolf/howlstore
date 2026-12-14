import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// Above Activity in the sidebar while one password unlocks the store: the pup wears the key, the time left counts down,
// and Lock ends the unlock at once. Collapsed, only the pup shows; a click locks.
AbstractButton {
    id: chip
    property real until: 0          // Milliseconds since 1970 (store.unlockedUntil); 0 while locked
    property bool compact: false
    property real now: Date.now()
    readonly property int secondsLeft: Math.max(0, Math.ceil((until - now) / 1000))
    readonly property string time: Math.floor(secondsLeft / 60) + ":" + String(secondsLeft % 60).padStart(2, "0")
    readonly property color gold: palette.window.hslLightness > 0.5 ? "#9a6f00" : "#f5c542"

    visible: until > 0
    implicitHeight: compact ? 48 : 58
    hoverEnabled: true
    focusPolicy: Qt.StrongFocus
    Accessible.name: "Unlocked, " + time + " left. Lock now"
    ToolTip.visible: hovered && compact
    ToolTip.text: "Unlocked · " + time + " left · click to lock"
    HoverHandler { cursorShape: chip.compact ? Qt.PointingHandCursor : Qt.ArrowCursor }
    onClicked: if (compact) lockNow()
    signal lockNow()

    Timer { interval: 1000; repeat: true; running: chip.visible; triggeredOnStart: true; onTriggered: chip.now = Date.now() }
    onVisibleChanged: if (visible) ping.restart()

    background: Rectangle {
        radius: 10
        color: chip.compact && (chip.hovered || chip.activeFocus) ? chip.palette.button : chip.compact ? "transparent" : chip.palette.base
        border.width: chip.compact ? 0 : 1
        border.color: Qt.alpha(chip.gold, 0.6)
        Rectangle {  // A ring that spreads once when the store unlocks
            id: ring
            anchors.fill: parent
            radius: parent.radius
            color: "transparent"
            border.color: chip.gold
            border.width: 2
            opacity: 0
            ParallelAnimation {
                id: ping
                NumberAnimation { target: ring; property: "opacity"; from: 0.9; to: 0; duration: 900; easing.type: Easing.OutCubic }
                NumberAnimation { target: ring; property: "anchors.margins"; from: 0; to: -8; duration: 900; easing.type: Easing.OutCubic }
            }
        }
    }

    leftPadding: compact ? 0 : 6
    rightPadding: compact ? 0 : 4
    contentItem: RowLayout {
        spacing: 4
        Item {  // The pup's head with the key on its collar
            Layout.preferredWidth: 30
            Layout.preferredHeight: 46
            Layout.alignment: Qt.AlignCenter
            PupHead { x: 8; y: 27; scale: 0.7; keyed: chip.visible; transformOrigin: Item.TopLeft }
        }
        ColumnLayout {
            visible: !chip.compact
            spacing: 0
            Layout.fillWidth: true
            Label { text: "Unlocked"; font.bold: true; Layout.fillWidth: true; Layout.minimumWidth: implicitWidth }
            Label {
                text: chip.time + " left"
                color: chip.palette.placeholderText
                font.features: { "tnum": 1 }
                Layout.fillWidth: true
            }
        }
        ToolButton {
            visible: !chip.compact
            icon.name: "object-locked"
            display: AbstractButton.IconOnly
            Accessible.name: "Lock now"
            ToolTip.visible: hovered
            ToolTip.text: "Lock now: the next change asks for the password again"
            onClicked: chip.lockNow()
        }
    }
}
