// cxx-qt-lib has no QApplication, and the KDE style for Qt Quick Controls needs one, so the window starts here. One window per
// user: a second start (a KRunner suggestion, a link, the menu) hands its request to the running one over the session bus.
#include "shell.h"
#include "agent.h"
#include <PolkitQt1/Subject>
#include <QApplication>
#include <QDBusConnection>
#include <QDBusMessage>
#include <QDBusVirtualObject>
#include <QIcon>
#include <QMessageBox>
#include <QPointer>
#include <QElapsedTimer>
#include <QFile>
#include <QDir>
#include <QFileSystemWatcher>
#include <QMenu>
#include <QProcess>
#include <QSystemTrayIcon>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQmlEngine>
#include <QQmlExpression>
#include <QWheelEvent>
#include <QQuickImageProvider>
#include <QQuickStyle>
#include <QQuickWindow>
#include <QTimer>
#include <QUrl>

static const char *service = "io.github.laskywolf.HowlStore";
static QPointer<QWindow> mainWindow;  // Message boxes stay on top of it when no other window has the focus

bool message_box(int kind, const QString &title, const QString &text) {
    QMessageBox box(kind == 1 ? QMessageBox::Warning : kind == 2 ? QMessageBox::Question : QMessageBox::Information, title, text,
                    kind == 2 ? QMessageBox::Yes | QMessageBox::No : QMessageBox::Ok);
    box.setTextFormat(Qt::PlainText);  // Names from files and catalogues are shown as written, never as markup
    box.winId();  // Creates the native window, so it can be tied to the window that asked
    if (QWindow *parent = QGuiApplication::focusWindow() ? QGuiApplication::focusWindow() : mainWindow.data()) box.windowHandle()->setTransientParent(parent);
    return box.exec() == (kind == 2 ? QMessageBox::Yes : QMessageBox::Ok);
}

// The bus object other programs call: Open(link) shows the link in the window. A virtual object needs no moc.
class OpenService : public QDBusVirtualObject {
public:
    explicit OpenService(QObject *root) : root(root) {}
    bool handleMessage(const QDBusMessage &message, const QDBusConnection &connection) override {
        if (message.member() != "Open" || message.arguments().size() != 1) return false;
        QMetaObject::invokeMethod(root, "openRequest", Q_ARG(QVariant, message.arguments().first()));
        connection.send(message.createReply());
        return true;
    }
    QString introspect(const QString &path) const override {
        Q_UNUSED(path);
        return QString("<interface name=\"%1\"><method name=\"Open\"><arg name=\"link\" type=\"s\" direction=\"in\"/></method></interface>").arg(service);
    }
private:
    QObject *root;
};

// image://icon/NAME|FALLBACK|SCALE: a theme icon, as QIcon::fromTheme draws it for widgets (symbolic icons follow the palette).
class IconProvider : public QQuickImageProvider {
public:
    IconProvider() : QQuickImageProvider(QQuickImageProvider::Pixmap) {}
    QPixmap requestPixmap(const QString &id, QSize *size, const QSize &requested) override {
        const QStringList names = QUrl::fromPercentEncoding(id.toUtf8()).split('|');  // The URL arrives with | encoded
        QIcon icon = QIcon::fromTheme(names.value(0));
        if (icon.isNull()) icon = QIcon::fromTheme(names.value(1, "application-x-executable"));
        const qreal scale = qMax(1.0, names.value(2, "1").toDouble());
        const QSize want = requested.isValid() && !requested.isEmpty() ? requested : QSize(48, 48);
        // Ask for the logical size: the theme then draws the 16 px icon for a 16 px place, not the 22 px one
        const QPixmap pixmap = icon.pixmap((QSizeF(want) / scale).toSize(), scale);
        if (size) *size = pixmap.size();
        return pixmap;
    }
};

int run_shell(rust::Str url, rust::Str link) {
    static int argc = 1;
    static char name[] = "howl-store";
    static char *argv[] = {name, nullptr};
    QApplication app(argc, argv);
    app.setApplicationName("HowlStore");
    app.setOrganizationName("HowlStore");
    app.setDesktopFileName("io.github.laskywolf.HowlStore");  // Matches the installed launcher, so the task bar shows the right icon
    app.setWindowIcon(QIcon::fromTheme("io.github.laskywolf.HowlStore"));
    if (QIcon::themeName().isEmpty()) QIcon::setThemeName("breeze");
    QIcon::setFallbackThemeName("breeze");
    if (qEnvironmentVariableIsEmpty("QT_QUICK_CONTROLS_STYLE")) QQuickStyle::setStyle("org.kde.desktop");

    const QString request = QString::fromUtf8(link.data(), int(link.size()));
    const bool check = qEnvironmentVariableIsSet("HOWLSTORE_QUIT_AFTER_MS");  // Checks run beside the store the person has open
    auto bus = QDBusConnection::sessionBus();
    if (!check && bus.isConnected() && !bus.registerService(service)) {
        QDBusMessage call = QDBusMessage::createMethodCall(service, "/", service, "Open");
        call << request;
        if (bus.call(call, QDBus::Block, 5000).type() != QDBusMessage::ErrorMessage) return 0;
    }

    QQmlApplicationEngine engine;
    engine.addImageProvider("icon", new IconProvider);
    // HowlStore's own password agent, for this process only: polkit asks it when the store itself runs pkexec. When it
    // cannot register, polkit asks the desktop's agent as before.
    auto *agent = new RootAgent(&app);
    if (!agent->registerListener(PolkitQt1::UnixProcessSubject(QCoreApplication::applicationPid()), "/io/github/laskywolf/HowlStore/PasswordAgent"))
        qWarning("HowlStore: cannot register its password agent; the desktop's agent asks instead");
    else engine.rootContext()->setContextProperty("rootAgent", agent);
    engine.load(QUrl(QString::fromUtf8(url.data(), int(url.size()))));
    if (engine.rootObjects().isEmpty()) return 1;
    QObject *root = engine.rootObjects().first();
    mainWindow = qobject_cast<QWindow *>(root);
    // HOWLSTORE_PREVIEW: a page and states to show for a screenshot, e.g. "installed,expanded" (see Main.qml)
    if (qEnvironmentVariableIsSet("HOWLSTORE_PREVIEW")) root->setProperty("preview", qEnvironmentVariable("HOWLSTORE_PREVIEW"));
    // "password": a real polkit request to the store's own agent, to see its window (nothing runs: the check quits first)
    if (check && qEnvironmentVariable("HOWLSTORE_PREVIEW").split(',').contains("password")) (new QProcess(&app))->start("pkexec", {"/usr/bin/true"});
    OpenService open(root);
    if (!check && bus.isConnected()) bus.registerVirtualObject("/", &open);
    if (!request.isEmpty()) QMetaObject::invokeMethod(root, "openRequest", Q_ARG(QVariant, request));

    // For checks without a person: HOWLSTORE_SCRIPT plays input from a file, one step per line:
    // "wait MS", "move X Y", "click X Y", "wheel X Y DY" (DY in wheel steps of 120), "touchpad X Y DX DY" (pixels; "touchpad X Y 0 0" lifts the fingers), "type TEXT", "key NAME", "shot PATH",
    // "eval JS" (prints the result).
    // The store quits after the last step.
    if (check && qEnvironmentVariableIsSet("HOWLSTORE_SCRIPT")) {
        QFile file(qEnvironmentVariable("HOWLSTORE_SCRIPT"));
        if (!file.open(QIODevice::ReadOnly)) { qWarning("HOWLSTORE_SCRIPT: cannot read the file"); return 1; }
        const QStringList steps = QString::fromUtf8(file.readAll()).split('\n', Qt::SkipEmptyParts);
        static QElapsedTimer clock; clock.start();  // Real timestamps: Qt Quick measures wheel and drag speed between events
        auto *step = new std::function<void(int)>;
        *step = [&app, root, steps, step](int i) {
            if (i >= steps.size()) { app.quit(); return; }
            const QString line = steps[i].trimmed();
            const QString verb = line.section(' ', 0, 0), rest = line.section(' ', 1);
            const QStringList a = rest.split(' ', Qt::SkipEmptyParts);
            auto *window = qobject_cast<QQuickWindow *>(root->property("shotTarget").value<QObject *>());
            if (!window) window = qobject_cast<QQuickWindow *>(root);
            int delay = 0;
            const QPointF at = a.size() >= 2 ? QPointF(a[0].toDouble(), a[1].toDouble()) : QPointF();
            const QPointF global = window->mapToGlobal(at);
            if (verb == "wait") delay = a.value(0).toInt();
            else if (verb == "move") { QMouseEvent e(QEvent::MouseMove, at, at, global, Qt::NoButton, Qt::NoButton, Qt::NoModifier); e.setTimestamp(clock.elapsed()); QCoreApplication::sendEvent(window, &e); }
            else if (verb == "click") {
                QMouseEvent press(QEvent::MouseButtonPress, at, at, global, Qt::LeftButton, Qt::LeftButton, Qt::NoModifier); press.setTimestamp(clock.elapsed()); QCoreApplication::sendEvent(window, &press);
                QMouseEvent release(QEvent::MouseButtonRelease, at, at, global, Qt::LeftButton, Qt::NoButton, Qt::NoModifier); release.setTimestamp(clock.elapsed()); QCoreApplication::sendEvent(window, &release);
            } else if (verb == "wheel") {
                QWheelEvent e(at, global, QPoint(), QPoint(0, -int(a.value(2).toDouble() * 120)), Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
                e.setTimestamp(clock.elapsed()); QCoreApplication::sendEvent(window, &e);
            } else if (verb == "touchpad") {  // "touchpad X Y DX DY": one trackpad event of DX, DY pixels (positive DY scrolls down)
                // As a compositor sends them: an empty ScrollBegin when the fingers land, ScrollUpdate while they move, ScrollEnd
                static bool touching = false;
                const QPoint pixels(-a.value(2).toInt(), -a.value(3).toInt());
                const auto send = [&](QPoint delta, Qt::ScrollPhase phase) {
                    QWheelEvent e(at, global, delta, delta, Qt::NoButton, Qt::NoModifier, phase, false, Qt::MouseEventSynthesizedBySystem);
                    e.setTimestamp(clock.elapsed()); QCoreApplication::sendEvent(window, &e);
                };
                if (!touching && !pixels.isNull()) send(QPoint(), Qt::ScrollBegin);
                touching = !pixels.isNull();
                send(pixels, touching ? Qt::ScrollUpdate : Qt::ScrollEnd);
            } else if (verb == "type" || verb == "key") {  // "type TEXT" types characters; "key NAME" presses Return, Escape, Down, Up, Tab
                const QHash<QString, int> names = {{"Return", Qt::Key_Return}, {"Escape", Qt::Key_Escape}, {"Down", Qt::Key_Down}, {"Up", Qt::Key_Up}, {"Tab", Qt::Key_Tab}, {"Backspace", Qt::Key_Backspace}};
                const QList<QPair<int, QString>> keys = verb == "key" ? QList<QPair<int, QString>>{{names.value(rest), QString()}} : [&] {
                    QList<QPair<int, QString>> list;
                    for (const QChar c : rest) list.append({c.toUpper().unicode(), QString(c)});
                    return list;
                }();
                for (const auto &[code, text] : keys) {
                    QKeyEvent press(QEvent::KeyPress, code, Qt::NoModifier, text); QCoreApplication::sendEvent(window, &press);
                    QKeyEvent release(QEvent::KeyRelease, code, Qt::NoModifier, text); QCoreApplication::sendEvent(window, &release);
                }
            } else if (verb == "shot") window->grabWindow().save(rest);
            else if (verb == "eval") {
                QQmlExpression expression(qmlContext(root), root, rest);  // The root file's own context, so its ids work
                const QVariant value = expression.evaluate();
                fprintf(stderr, "eval %s => %s\n", qPrintable(rest), qPrintable(expression.hasError() ? expression.error().toString() : value.toString()));
            } else if (!line.startsWith('#')) qWarning().noquote() << "HOWLSTORE_SCRIPT: unknown step" << line;
            QTimer::singleShot(delay, &app, [step, i] { (*step)(i + 1); });
        };
        QTimer::singleShot(qEnvironmentVariableIntValue("HOWLSTORE_QUIT_AFTER_MS"), &app, [step] { (*step)(0); });
    } else if (check) {  // Save the window to HOWLSTORE_SCREENSHOT, then quit
        QTimer::singleShot(qEnvironmentVariableIntValue("HOWLSTORE_QUIT_AFTER_MS"), &app, [&app, root] {
            const QString shot = qEnvironmentVariable("HOWLSTORE_SCREENSHOT");
            // The root's shotTarget names another window to save, e.g. the Activity window
            auto *window = qobject_cast<QQuickWindow *>(root->property("shotTarget").value<QObject *>());
            if (!window) window = qobject_cast<QQuickWindow *>(root);
            if (window && !shot.isEmpty()) window->grabWindow().save(shot);
            app.quit();
        });
    }
    return app.exec();
}

// `howl-store --tray`, started at login: the store's line icon in the system tray. Every 6 hours, and when pacman or
// Flatpak change the installed packages, it runs `program --check-updates` at the lowest priority. That check prints the
// number of updates first, then notifies. A click on the icon opens the Updates page.
int run_tray(rust::Str program_path) {
    static int argc = 1;
    static char name[] = "howl-store";
    static char *argv[] = {name, nullptr};
    QApplication app(argc, argv);
    app.setApplicationName("HowlStore");
    app.setOrganizationName("HowlStore");
    app.setDesktopFileName("io.github.laskywolf.HowlStore");
    app.setQuitOnLastWindowClosed(false);
    auto bus = QDBusConnection::sessionBus();
    if (bus.isConnected() && !bus.registerService(QString(service) + ".Tray")) return 0;  // Already in the tray
    const QString program = QString::fromUtf8(program_path.data(), int(program_path.size()));

    QSystemTrayIcon tray(QIcon::fromTheme("io.github.laskywolf.HowlStore-symbolic"));
    tray.setToolTip("HowlStore");
    const auto openUpdates = [program] { QProcess::startDetached(program, {"--updates"}); };
    QProcess check;
    bool counted = false;
    const auto start = [&] {
        if (check.state() != QProcess::NotRunning) return;
        counted = false;
        tray.setToolTip("HowlStore: checking for updates…");
        check.start("nice", {"-n", "19", "ionice", "-c", "3", program, "--check-updates"});
    };
    QObject::connect(&check, &QProcess::readyReadStandardOutput, [&] {
        if (counted || !check.canReadLine()) return;
        counted = true;
        const int count = check.readLine().trimmed().toInt();
        tray.setToolTip(count == 0 ? "HowlStore: up to date" : count == 1 ? "HowlStore: 1 update available"
                                                                          : QString("HowlStore: %1 updates available").arg(count));
    });
    QObject::connect(&check, &QProcess::finished, [&] { if (!counted) tray.setToolTip("HowlStore: couldn't check for updates"); });

    QMenu menu;
    menu.addAction(QIcon::fromTheme("system-software-update"), "Show updates", openUpdates);
    menu.addAction(QIcon::fromTheme("view-refresh"), "Check now", start);
    menu.addSeparator();
    menu.addAction(QIcon::fromTheme("application-exit"), "Quit", &app, &QCoreApplication::quit);
    tray.setContextMenu(&menu);
    QObject::connect(&tray, &QSystemTrayIcon::activated, [&](QSystemTrayIcon::ActivationReason reason) {
        if (reason == QSystemTrayIcon::Trigger) openUpdates();
    });
    tray.show();

    QTimer every;
    QObject::connect(&every, &QTimer::timeout, start);
    every.start(6 * 60 * 60 * 1000);
    QTimer::singleShot(5 * 60 * 1000, start);  // Gives the network and the desktop time to start
    // Installed packages changed (an update ran): count again once things settle
    QTimer settle;
    settle.setSingleShot(true);
    settle.setInterval(2 * 60 * 1000);
    QObject::connect(&settle, &QTimer::timeout, start);
    QFileSystemWatcher installed;
    // pacman's database folder, and the file Flatpak touches after each change (system and user installs)
    for (const QString &path : {QString("/var/lib/pacman/local"), QString("/var/lib/flatpak/.changed"), QDir::homePath() + "/.local/share/flatpak/.changed"})
        if (QFile::exists(path)) installed.addPath(path);
    QObject::connect(&installed, &QFileSystemWatcher::directoryChanged, [&settle] { settle.start(); });
    QObject::connect(&installed, &QFileSystemWatcher::fileChanged, [&settle] { settle.start(); });
    return app.exec();
}
