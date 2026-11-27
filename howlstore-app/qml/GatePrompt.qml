import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// The question of HowlStore's own polkit agent (`rootAgent`, see cpp/agent.h), in the window of the operation that waits
// for it. It names what polkit unlocks. The typed text goes from the field straight to the agent, which empties the
// field: no QML property or JavaScript string holds it.
Rectangle {
    id: gate
    readonly property var agent: typeof rootAgent !== "undefined" ? rootAgent : null
    readonly property bool asking: !!agent && agent.active
    readonly property bool shy: field.activeFocus && field.length > 0 && !field.echo   // The pup looks away
    readonly property color gold: palette.window.hslLightness > 0.5 ? "#9a6f00" : "#f5c542"
    readonly property color negative: palette.window.hslLightness > 0.5 ? "#c0392b" : "#ff6b6b"

    implicitHeight: column.implicitHeight + 24
    radius: 10
    color: palette.base
    border.width: 1
    border.color: palette.mid

    function answer() {
        if (field.length > 0 && !agent.checking) agent.respond(field)
    }
    function focusField() {
        if (asking && agent.prompt !== "" && !agent.checking) field.forceActiveFocus()
    }
    Connections {
        target: gate.agent
        function onChanged() { gate.focusField() }
    }
    onVisibleChanged: focusField()

    ColumnLayout {
        id: column
        x: 12
        y: 12
        width: parent.width - 24
        spacing: 8

        RowLayout {
            spacing: 8
            Layout.fillWidth: true
            Lucide { name: "lock"; color: gate.gold; width: 18; height: 18; Layout.alignment: Qt.AlignTop }
            Label {
                text: gate.agent?.description || "HowlStore needs your password"
                font.bold: true
                wrapMode: Text.Wrap
                textFormat: Text.PlainText
                Layout.fillWidth: true
            }
        }
        Label {
            text: gate.agent?.message ?? ""
            visible: text !== ""
            wrapMode: Text.Wrap
            textFormat: Text.PlainText
            Layout.fillWidth: true
        }
        // What polkit was asked for, as polkit names it: a lookalike window could not know it
        Label {
            text: "polkit action " + (gate.agent?.actionId ?? "") + (gate.agent?.user ? " · password of " + gate.agent.user : "")
            color: palette.placeholderText
            font.pointSize: Application.font.pointSize - 1
            wrapMode: Text.WrapAnywhere
            textFormat: Text.PlainText
            Layout.fillWidth: true
        }
        // Text from PAM: "Place your finger on the reader", "Check your phone"
        Label {
            text: gate.agent?.info ?? ""
            visible: text !== ""
            wrapMode: Text.Wrap
            textFormat: Text.PlainText
            Layout.fillWidth: true
        }
        RowLayout {
            spacing: 8
            Layout.fillWidth: true
            TextField {
                id: field
                readonly property bool echo: gate.agent?.echo ?? false
                visible: (gate.agent?.prompt ?? "") !== ""
                enabled: !(gate.agent?.checking ?? true)
                echoMode: echo ? TextInput.Normal : TextInput.Password
                placeholderText: (gate.agent?.prompt ?? "").replace(/:\s*$/, "")
                inputMethodHints: Qt.ImhSensitiveData | Qt.ImhNoPredictiveText | Qt.ImhNoAutoUppercase | (echo ? 0 : Qt.ImhHiddenText)
                Accessible.name: placeholderText
                Layout.fillWidth: true
                onAccepted: gate.answer()
            }
            BusyIndicator {
                visible: gate.agent?.checking ?? false
                running: visible
                Layout.preferredWidth: 28
                Layout.preferredHeight: 28
            }
            Label {
                visible: !field.visible
                text: gate.agent?.checking ? "Checking…" : ""
                color: palette.placeholderText
                Layout.fillWidth: true
            }
            Button {
                visible: field.visible
                text: "Unlock"
                highlighted: true
                enabled: field.length > 0 && !(gate.agent?.checking ?? true)
                onClicked: gate.answer()
            }
            Button {
                text: "Not now"
                onClicked: gate.agent.cancel()
            }
        }
        Label {
            text: gate.agent?.error ?? ""
            visible: text !== ""
            color: gate.negative
            wrapMode: Text.Wrap
            textFormat: Text.PlainText
            Layout.fillWidth: true
        }
    }
}
