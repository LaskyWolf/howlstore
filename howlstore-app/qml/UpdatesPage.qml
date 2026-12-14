import QtQuick
import org.howlstore.app
import QtQuick.Controls
import QtQuick.Layouts

// Updates: a list only when there is something to update, otherwise a short message.
// System Update stays at the bottom of the window and runs everything in one go.
Item {
    id: page
    required property var window
    property Flickable flickable: flick
    readonly property var store: window.store
    readonly property var updates: window.updates
    readonly property var flow: window.updatesFlow

    readonly property var rows: { updates.entries; store.installed; return JSON.parse(updates.rows(store.installed)) }
    readonly property var groups: ["Apps", "System packages"].map(g => ({ title: g, rows: rows.filter(r => r.group === g) })).filter(g => g.rows.length > 0)
    readonly property var installedIds: new Set(JSON.parse(store.installed).map(a => a.id))
    readonly property bool pending: updates.systemCount > 0
    readonly property var installedApps: JSON.parse(store.installed)
    property string planning: ""  // The Arch package whose update is being worked out

    // The installed app of an update row; the AUR rows are "AUR / local" there
    function installedApp(row) {
        const source = row.source === "AUR" ? "AUR / local" : row.source
        return installedApps.find(a => a.id === row.id && a.source === source)
    }
    // Same as Installed: the catalogue page, or what the system knows about an app the catalogue does not list
    function openApp(app) {
        const key = window.catalog.installedKey(app.id, app.source)
        if (key !== "") window.openDetails(key, app.source === "Flatpak" ? "Flatpak · " + app.remote : "")
        else window.openDetails("installed:" + app.id, app.source === "Other" ? "" : app.source)
    }
    Connections {
        target: page.updates
        function onArchUpdatePlanned(id, text) {
            page.planning = ""
            const plan = JSON.parse(text)
            if (plan.error) { page.window.dialogs.warning("Cannot update " + id, plan.error); return }
            const others = plan.packages.slice(1)
            if (others.length > 0) {
                const shown = others.slice(0, 15).join(", ") + (others.length > 15 ? " and " + (others.length - 15) + " more" : "")
                const question = id + " can only update together with " + others.length + " more package" + (others.length === 1 ? "" : "s") + ":\n\n"
                    + shown + "\n\nThey use what this update changes and were rebuilt for its new versions. Arch packages are made to update "
                    + "together: updating only part of them can stop programs from starting.\n\nUpdate all " + plan.packages.length + "?"
                if (!page.window.dialogs.question("Update " + id, question)) return
            }
            page.window.queueJob(plan.job.lane, plan.job)
        }
    }

    // Screenshots with sample results: "updates,available" and the like; "updates,confirm" opens
    // the System Update confirmation.
    Connections {
        target: page.window
        function onPreviewChanged() {
            const parts = page.window.preview.split(",")
            const state = ["idle", "checking", "failed", "available", "apps"].find(s => parts.includes(s))
            if (parts[0] === "updates" && state) page.updates.preview(state)
            if (parts.includes("confirm")) { page.confirmUpdate(); page.window.shotTarget = confirm }
        }
    }

    function confirmUpdate() {
        const settings = window.settings
        confirm.ask(updates.systemUpdateText(String(settings.value("lastSystemUpdate", ""))),
                    rows.filter(r => r.source === "AUR").length, updates.hasProgram("paru"),
                    String(settings.value("updateAur", true)) === "true", String(settings.value("updateDevel", false)) === "true")
    }
    UpdatesConfirm {
        id: confirm
        transientParent: page.Window.window
        onAccepted: (aur, devel) => {
            if (aurCount > 0 && hasParu) page.window.settings.setValue("updateAur", aur)
            if (hasParu) page.window.settings.setValue("updateDevel", devel)
            const op = JSON.parse(page.updates.systemUpdateJob())
            page.window.queueJob(op.lane, op)
            // AUR updates are reviewed one by one meanwhile; their build waits in the queue until the system is updated
            if (aur || devel) page.window.aurReview.startUpdates(JSON.stringify(aur ? page.rows.filter(r => r.source === "AUR").map(r => r.id) : []), devel)
        }
    }

    Flickable {
        id: flick
        PageWheel { target: flick }  // Mouse wheel as in Plasma; trackpad with inertia
        anchors.fill: parent
        contentWidth: width
        contentHeight: Math.max(height, body.implicitHeight + 16 + 24)
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollBar { id: scrollBar }

        ColumnLayout {
            id: body
            x: 20
            y: 16
            // The page is always a little taller than the window, so its scroll bar always keeps its room
            width: flick.width - 40 - scrollBar.width
            height: flick.contentHeight - 16 - 24
            spacing: 16

            Item { id: slot; Layout.fillWidth: true; Layout.preferredHeight: sticky.slotHeight }

            ColumnLayout {  // Nothing listed: checking, failed, not checked yet, or up to date
                visible: page.groups.length === 0
                readonly property bool failed: page.updates.checked && page.updates.problems !== ""
                readonly property var look: page.updates.loading ? ["refresh", palette.placeholderText, "Checking for updates…", ""]
                    : failed ? ["circle-x", "#da4453", "Couldn't check for updates", page.updates.problems]
                    : !page.updates.checked ? ["refresh", palette.placeholderText, "Updates haven't been checked yet", "Use the refresh button above."]
                    : ["circle-check", "#27ae60", "You're all up to date", "Your apps and system packages are current."]
                id: empty
                Layout.fillWidth: true
                Layout.fillHeight: true
                Layout.minimumHeight: 340
                spacing: 10
                Item { Layout.fillHeight: true; Layout.fillWidth: true }
                Lucide { name: empty.look[0]; color: empty.look[1]; Layout.preferredWidth: 72; Layout.preferredHeight: 72; weight: 1.4; Layout.alignment: Qt.AlignHCenter }
                Label { text: empty.look[2]; font.pointSize: 18; font.bold: true; textFormat: Text.PlainText; Layout.alignment: Qt.AlignHCenter }
                Label {  // Empty while checking, and still keeping its line
                    text: empty.look[3]
                    textFormat: Text.PlainText
                    color: palette.placeholderText
                    horizontalAlignment: Text.AlignHCenter
                    wrapMode: Text.Wrap
                    Layout.minimumWidth: 380
                    Layout.alignment: Qt.AlignHCenter
                }
                Item { Layout.fillHeight: true; Layout.fillWidth: true }
            }

            Repeater {
                model: page.groups
                ColumnLayout {
                    id: group
                    required property var modelData
                    spacing: 16
                    Layout.fillWidth: true
                    Label { text: group.modelData.title + " · " + group.modelData.rows.length; font.bold: true; textFormat: Text.PlainText }
                    Rectangle {
                        Layout.fillWidth: true
                        implicitHeight: rowsColumn.implicitHeight + 20
                        radius: 10
                        color: palette.alternateBase
                        ColumnLayout {
                            id: rowsColumn
                            x: 14
                            y: 10
                            width: parent.width - 28
                            spacing: 4
                            Repeater {
                                model: group.modelData.rows
                                // Opens the app's page, as a row of Installed does, when the app is installed
                                AbstractButton {
                                    id: row
                                    required property var modelData
                                    readonly property bool own: modelData.source === "Flatpak" || modelData.source === "AppImage"
                                    readonly property var app: page.installedApp(modelData)
                                    // Not `enabled`: that would also grey out the Update button
                                    readonly property bool opens: app !== undefined
                                    hoverEnabled: opens
                                    focusPolicy: opens ? Qt.StrongFocus : Qt.NoFocus
                                    Layout.fillWidth: true
                                    implicitHeight: Math.max(56, content.implicitHeight)
                                    leftPadding: 8
                                    rightPadding: 8
                                    Accessible.name: modelData.name
                                    onClicked: if (opens) page.openApp(app)
                                    Keys.onReturnPressed: clicked()
                                    Keys.onEnterPressed: clicked()
                                    HoverHandler { enabled: row.opens; cursorShape: Qt.PointingHandCursor }
                                    background: Rectangle {
                                        radius: 8
                                        color: row.activeFocus ? row.palette.midlight : row.hovered ? row.palette.button : "transparent"
                                    }
                                    contentItem: RowLayout {
                                    id: content
                                    spacing: 12
                                    AppIcon {
                                        // An AppImage the installed list does not know shows the package icon
                                        icon: row.modelData.source === "AppImage" && !page.installedIds.has(row.modelData.id) ? "package-x-generic" : row.modelData.icon
                                        fallback: row.own ? "application-x-executable" : "package-x-generic"
                                        Layout.preferredWidth: 40
                                        Layout.preferredHeight: 40
                                    }
                                    ColumnLayout {
                                        spacing: 2
                                        Layout.fillWidth: true
                                        Label { text: row.modelData.name; font.bold: true; wrapMode: Text.Wrap; textFormat: Text.PlainText; Layout.fillWidth: true }
                                        Label {
                                            readonly property bool plain: row.modelData.version.startsWith("Version ")
                                            text: row.modelData.version
                                            textFormat: plain ? Text.PlainText : Text.RichText
                                            color: palette.placeholderText
                                            wrapMode: Text.Wrap
                                            Layout.fillWidth: true
                                        }
                                    }
                                    Button {
                                        readonly property bool checking: page.planning === row.modelData.id && row.modelData.source === "Arch"
                                        visible: row.modelData.action !== "none"
                                        enabled: row.modelData.action === "update" && page.planning === ""
                                        text: checking ? "Checking…" : "Update"
                                        icon.name: "system-software-update"
                                        Layout.minimumHeight: 34
                                        HoverHandler { cursorShape: Qt.PointingHandCursor }
                                        ToolTip.visible: hovered && row.modelData.action === "system"
                                        ToolTip.text: "System packages update together with System Update."
                                        onClicked: {
                                            if (row.modelData.source === "Arch") {
                                                page.planning = row.modelData.id
                                                page.updates.planArchUpdate(row.modelData.id)
                                                return
                                            }
                                            if (row.modelData.source === "AUR") {  // Reviewed first, like an install
                                                page.window.aurReview.startUpdates(JSON.stringify([row.modelData.id]), false)
                                                return
                                            }
                                            const op = page.updates.updateOneJob(row.modelData.id, row.modelData.source)
                                            if (op !== "") page.window.queueJob(JSON.parse(op).lane, JSON.parse(op))
                                        }
                                    }
                                    SourceBadge { source: row.modelData.source; Layout.preferredWidth: 28; Layout.preferredHeight: 28 }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Item { Layout.fillHeight: true; visible: page.groups.length > 0 }
            Item { id: footerSlot; Layout.fillWidth: true; Layout.preferredHeight: 44 }
        }
    }

    InstalledStickyBar {
        id: sticky
        flickable: flick
        slot: slot
        scrollBarWidth: scrollBar.visible ? scrollBar.width : 0
        Label { text: "Updates"; font.pointSize: 23; font.bold: true; textFormat: Text.PlainText }
        // Same place as the search row of Installed: what the last check found, and the button to run it again.
        RowLayout {
            spacing: 8
            Layout.fillWidth: true
            TextField {  // Looks like the search bar of Installed
                readOnly: true
                focusPolicy: Qt.NoFocus
                leftPadding: 8
                text: page.updates.loading ? "Checking…" : page.updates.checked ? "Checked at " + page.updates.checkedAt : ""
                Layout.fillWidth: true
                Layout.minimumHeight: 38
            }
            Repeater {
                model: [["package", "Find orphan packages"], ["refresh", "Check for updates"]]
                Button {
                    required property var modelData
                    required property int index
                    enabled: index === 0 || !page.updates.loading
                    visible: index !== 0 || SystemInfo.arch  // Orphan packages are a pacman idea
                    Layout.preferredWidth: 38
                    Layout.preferredHeight: 38
                    Accessible.name: modelData[1]
                    ToolTip.visible: hovered
                    ToolTip.text: modelData[1]
                    HoverHandler { cursorShape: Qt.PointingHandCursor }
                    contentItem: Item { Lucide { anchors.centerIn: parent; width: 16; height: 16; name: modelData[0]; color: palette.buttonText } }
                    onClicked: index === 0 ? page.flow.showOrphans(false) : page.updates.check(page.store.installed)
                }
            }
        }
    }

    // The mirror of the sticky header: System Update stays 24 px above the bottom of the window while
    // the page is longer than it, on the window colour with a Mid line above.
    Item {
        id: footer
        readonly property real home: body.y + footerSlot.y - flick.contentY
        readonly property bool stuck: home + 44 + 24 > page.height
        x: 0
        width: flick.width
        y: stuck ? page.height - 44 - 24 - 8 : home
        height: stuck ? 44 + 8 + 24 : 44
        Rectangle {
            anchors.fill: parent
            visible: footer.stuck
            color: palette.window
            Rectangle { width: parent.width; height: 1; color: palette.mid }
        }
        Button {
            id: systemUpdate
            x: body.x
            y: footer.stuck ? 8 : 0
            width: body.width
            height: 44
            focusPolicy: Qt.StrongFocus
            HoverHandler { cursorShape: Qt.PointingHandCursor }
            ToolTip.visible: hovered
            ToolTip.text: SystemInfo.arch ? "Update the system, AUR packages, Flatpak apps and AppImages in one run, then list orphan packages"
                : "Update the system, Flatpak apps and AppImages in one run"
            onClicked: page.confirmUpdate()
            contentItem: Item {
                Row {
                    anchors.centerIn: parent
                    spacing: 4
                    Lucide { width: 16; height: 16; name: "package"; color: page.pending ? palette.active.highlightedText : palette.windowText; anchors.verticalCenter: parent.verticalCenter }
                    Label { text: "System Update"; color: page.pending ? palette.active.highlightedText : palette.buttonText; anchors.verticalCenter: parent.verticalCenter }
                }
            }
            // The accent colour while there is something for it to do, drawn over the style's frame (swapping the background
            // out and back left the button with no frame). Active colours also in an inactive window.
            Rectangle {
                visible: page.pending
                anchors.fill: parent
                z: -0.5  // Above the style's background (-1), below the label
                radius: 6
                color: palette.active.highlight
                border.width: systemUpdate.activeFocus ? 2 : 1
                border.color: systemUpdate.hovered || systemUpdate.activeFocus ? palette.active.highlightedText : palette.active.highlight
            }
        }
    }
}
