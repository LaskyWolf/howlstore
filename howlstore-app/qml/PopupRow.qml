import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// A row of the search suggestions and the drop-downs. The row under the mouse or the arrow keys is filled; the current
// choice has a tick.
ItemDelegate {
    id: row
    property bool current: false
    property int indent: 9
    leftInset: 0; rightInset: 0; topInset: 0; bottomInset: 0  // The Plasma style adds some
    implicitHeight: 34
    leftPadding: indent
    rightPadding: 9
    topPadding: 0
    bottomPadding: 0
    background: Rectangle {
        radius: 6
        color: row.down ? Qt.alpha(row.palette.highlight, 0.4) : row.highlighted || row.hovered ? Qt.alpha(row.palette.highlight, 0.25) : "transparent"
    }
    contentItem: RowLayout {
        spacing: 8
        Label {
            text: row.text
            textFormat: Text.PlainText
            color: row.palette.windowText
            font.bold: row.current
            elide: Text.ElideRight
            Layout.fillWidth: true
        }
        Lucide {
            visible: row.current
            name: "check"
            color: row.palette.windowText
            Layout.preferredWidth: 16
            Layout.preferredHeight: 16
        }
    }
}
