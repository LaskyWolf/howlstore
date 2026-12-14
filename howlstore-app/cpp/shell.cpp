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

// The window that script steps and screenshots act on: the root's shotTarget names another one, e.g. the Activity window
static QQuickWindow *targetWindow(QObject *root) {
    auto *window = qobject_cast<QQuickWindow *>(root->property("shotTarget").value<QObject *>());
    return window ? window : qobject_cast<QQuickWindow *>(root);
}

// For checks without a person: HOWLSTORE_SCRIPT plays input from a file, one step per line:
// "wait MS", "move X Y", "click X Y", "wheel X Y DY" (DY in wheel steps of 120), "touchpad X Y DX DY" (pixels; "touchpad X Y 0 0" lifts the fingers), "type TEXT", "key NAME", "shot PATH",
// "eval JS" (prints the result).
// The store quits after the last step.
struct ScriptStep {
    QObject *root;
    QQuickWindow *window;
    QString rest;        // Everything after the verb
    QStringList args;    // The same, split into words
    QPointF at, global;  // The first two words as a point in the window, and on the screen
};

static QElapsedTimer scriptClock;  // Real timestamps: Qt Quick measures wheel and drag speed between events

static void sendTimed(QQuickWindow *window, QInputEvent &event) {
    event.setTimestamp(scriptClock.elapsed());
    QCoreApplication::sendEvent(window, &event);
}

static int stepWait(const ScriptStep &s) { return s.args.value(0).toInt(); }

static int stepMove(const ScriptStep &s) {
    QMouseEvent e(QEvent::MouseMove, s.at, s.at, s.global, Qt::NoButton, Qt::NoButton, Qt::NoModifier);
    sendTimed(s.window, e);
    return 0;
}

static int stepClick(const ScriptStep &s) {
    QMouseEvent press(QEvent::MouseButtonPress, s.at, s.at, s.global, Qt::LeftButton, Qt::LeftButton, Qt::NoModifier);
    sendTimed(s.window, press);
    QMouseEvent release(QEvent::MouseButtonRelease, s.at, s.at, s.global, Qt::LeftButton, Qt::NoButton, Qt::NoModifier);
    sendTimed(s.window, release);
    return 0;
}

static int stepWheel(const ScriptStep &s) {
    QWheelEvent e(s.at, s.global, QPoint(), QPoint(0, -int(s.args.value(2).toDouble() * 120)), Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
    sendTimed(s.window, e);
    return 0;
}

// "touchpad X Y DX DY": one trackpad event of DX, DY pixels (positive DY scrolls down)
// As a compositor sends them: an empty ScrollBegin when the fingers land, ScrollUpdate while they move, ScrollEnd
static int stepTouchpad(const ScriptStep &s) {
    static bool touching = false;
    const QPoint pixels(-s.args.value(2).toInt(), -s.args.value(3).toInt());
    const auto send = [&s](QPoint delta, Qt::ScrollPhase phase) {
        QWheelEvent e(s.at, s.global, delta, delta, Qt::NoButton, Qt::NoModifier, phase, false, Qt::MouseEventSynthesizedBySystem);
        sendTimed(s.window, e);
    };
    if (!touching && !pixels.isNull()) send(QPoint(), Qt::ScrollBegin);
    touching = !pixels.isNull();
    send(pixels, touching ? Qt::ScrollUpdate : Qt::ScrollEnd);
    return 0;
}

static void pressKey(QQuickWindow *window, int code, const QString &text) {
    QKeyEvent press(QEvent::KeyPress, code, Qt::NoModifier, text);
    QCoreApplication::sendEvent(window, &press);
    QKeyEvent release(QEvent::KeyRelease, code, Qt::NoModifier, text);
    QCoreApplication::sendEvent(window, &release);
}

// "type TEXT" types characters
static int stepType(const ScriptStep &s) {
    for (const QChar c : s.rest) pressKey(s.window, c.toUpper().unicode(), QString(c));
    return 0;
}

// "key NAME" presses Return, Escape, Down, Up, Tab or Backspace
static int stepKey(const ScriptStep &s) {
    static const QHash<QString, int> names = {{"Return", Qt::Key_Return}, {"Escape", Qt::Key_Escape}, {"Down", Qt::Key_Down}, {"Up", Qt::Key_Up}, {"Tab", Qt::Key_Tab}, {"Backspace", Qt::Key_Backspace}};
    pressKey(s.window, names.value(s.rest), QString());
    return 0;
}

static int stepShot(const ScriptStep &s) {
    s.window->grabWindow().save(s.rest);
    return 0;
}

static int stepEval(const ScriptStep &s) {
    QQmlExpression expression(qmlContext(s.root), s.root, s.rest);  // The root file's own context, so its ids work
    const QVariant value = expression.evaluate();
    fprintf(stderr, "eval %s => %s\n", qPrintable(s.rest), qPrintable(expression.hasError() ? expression.error().toString() : value.toString()));
    return 0;
}

// Plays one line of the script and returns how long to wait before the next one
static int playStep(QObject *root, const QString &line) {
    static const QHash<QString, int (*)(const ScriptStep &)> handlers = {
        {"wait", stepWait}, {"move", stepMove}, {"click", stepClick}, {"wheel", stepWheel}, {"touchpad", stepTouchpad},
        {"type", stepType}, {"key", stepKey}, {"shot", stepShot}, {"eval", stepEval}};
    ScriptStep s{root, targetWindow(root), line.section(' ', 1), {}, {}, {}};
    s.args = s.rest.split(' ', Qt::SkipEmptyParts);
    if (s.args.size() >= 2) s.at = QPointF(s.args[0].toDouble(), s.args[1].toDouble());
    s.global = s.window->mapToGlobal(s.at);
    if (const auto handler = handlers.value(line.section(' ', 0, 0))) return handler(s);
    if (!line.startsWith('#')) qWarning().noquote() << "HOWLSTORE_SCRIPT: unknown step" << line;
    return 0;
}

// Starts HOWLSTORE_SCRIPT after HOWLSTORE_QUIT_AFTER_MS; false when the file cannot be read
static bool playScript(QApplication &app, QObject *root) {
    QFile file(qEnvironmentVariable("HOWLSTORE_SCRIPT"));
    if (!file.open(QIODevice::ReadOnly)) { qWarning("HOWLSTORE_SCRIPT: cannot read the file"); return false; }
    const QStringList steps = QString::fromUtf8(file.readAll()).split('\n', Qt::SkipEmptyParts);
    scriptClock.start();
    auto *step = new std::function<void(int)>;
    *step = [&app, root, steps, step](int i) {
        if (i >= steps.size()) { app.quit(); return; }
        const int delay = playStep(root, steps[i].trimmed());
        QTimer::singleShot(delay, &app, [step, i] { (*step)(i + 1); });
    };
    QTimer::singleShot(qEnvironmentVariableIntValue("HOWLSTORE_QUIT_AFTER_MS"), &app, [step] { (*step)(0); });
    return true;
}

// Saves the window to HOWLSTORE_SCREENSHOT after HOWLSTORE_QUIT_AFTER_MS, then quits
static void saveScreenshot(QApplication &app, QObject *root) {
    QTimer::singleShot(qEnvironmentVariableIntValue("HOWLSTORE_QUIT_AFTER_MS"), &app, [&app, root] {
        const QString shot = qEnvironmentVariable("HOWLSTORE_SCREENSHOT");
        QQuickWindow *window = targetWindow(root);
        if (window && !shot.isEmpty()) window->grabWindow().save(shot);
        app.quit();
    });
}

// A check plays HOWLSTORE_SCRIPT when it is set, else saves one screenshot; false when the script cannot be read
static bool startCheck(QApplication &app, QObject *root) {
    if (qEnvironmentVariableIsSet("HOWLSTORE_SCRIPT")) return playScript(app, root);
    saveScreenshot(app, root);
    return true;
}

static void setUpApplication(QApplication &app) {
    app.setApplicationName("HowlStore");
    app.setOrganizationName("HowlStore");
    app.setDesktopFileName("io.github.laskywolf.HowlStore");  // Matches the installed launcher, so the task bar shows the right icon
    app.setWindowIcon(QIcon::fromTheme("io.github.laskywolf.HowlStore"));
    if (QIcon::themeName().isEmpty()) QIcon::setThemeName("breeze");
    QIcon::setFallbackThemeName("breeze");
    if (qEnvironmentVariableIsEmpty("QT_QUICK_CONTROLS_STYLE")) QQuickStyle::setStyle("org.kde.desktop");
}

// True when a store already runs and took the request over the bus
static bool handedToRunningStore(QDBusConnection &bus, const QString &request) {
    if (!bus.isConnected() || bus.registerService(service)) return false;
    QDBusMessage call = QDBusMessage::createMethodCall(service, "/", service, "Open");
    call << request;
    return bus.call(call, QDBus::Block, 5000).type() != QDBusMessage::ErrorMessage;
}

// HowlStore's own password agent, for this process only: polkit asks it when the store itself runs pkexec. When it
// cannot register, polkit asks the desktop's agent as before.
static void registerAgent(QApplication &app, QQmlApplicationEngine &engine) {
    auto *agent = new RootAgent(&app);
    if (!agent->registerListener(PolkitQt1::UnixProcessSubject(QCoreApplication::applicationPid()), "/io/github/laskywolf/HowlStore/PasswordAgent"))
        qWarning("HowlStore: cannot register its password agent; the desktop's agent asks instead");
    else engine.rootContext()->setContextProperty("rootAgent", agent);
}

// Loads the QML window; null when it fails
static QObject *loadWindow(QApplication &app, QQmlApplicationEngine &engine, rust::Str url) {
    engine.addImageProvider("icon", new IconProvider);
    registerAgent(app, engine);
    engine.load(QUrl(QString::fromUtf8(url.data(), int(url.size()))));
    if (engine.rootObjects().isEmpty()) return nullptr;
    QObject *root = engine.rootObjects().first();
    mainWindow = qobject_cast<QWindow *>(root);
    return root;
}

// HOWLSTORE_PREVIEW: a page and states to show for a screenshot, e.g. "installed,expanded" (see Main.qml)
static void applyPreview(QApplication &app, QObject *root, bool check) {
    if (!qEnvironmentVariableIsSet("HOWLSTORE_PREVIEW")) return;
    root->setProperty("preview", qEnvironmentVariable("HOWLSTORE_PREVIEW"));
    // "password": a real polkit request to the store's own agent, to see its window (nothing runs: the check quits first)
    if (check && qEnvironmentVariable("HOWLSTORE_PREVIEW").split(',').contains("password")) (new QProcess(&app))->start("pkexec", {"/usr/bin/true"});
}

// Later starts hand their links over the bus; this start's own link opens now
static void serveRequests(QDBusConnection &bus, OpenService &open, QObject *root, const QString &request, bool check) {
    if (!check && bus.isConnected()) bus.registerVirtualObject("/", &open);
    if (!request.isEmpty()) QMetaObject::invokeMethod(root, "openRequest", Q_ARG(QVariant, request));
}

int run_shell(rust::Str url, rust::Str link) {
    static int argc = 1;
    static char name[] = "howl-store";
    static char *argv[] = {name, nullptr};
    QApplication app(argc, argv);
    setUpApplication(app);

    const QString request = QString::fromUtf8(link.data(), int(link.size()));
    const bool check = qEnvironmentVariableIsSet("HOWLSTORE_QUIT_AFTER_MS");  // Checks run beside the store the person has open
    auto bus = QDBusConnection::sessionBus();
    if (!check && handedToRunningStore(bus, request)) return 0;

    QQmlApplicationEngine engine;
    QObject *root = loadWindow(app, engine, url);
    if (!root) return 1;
    applyPreview(app, root, check);
    OpenService open(root);
    serveRequests(bus, open, root, request, check);
    if (check && !startCheck(app, root)) return 1;
    return app.exec();
}

// The tray tooltip for the number of updates the check printed.
static QString updateCountText(int count) {
    if (count == 0) return "HowlStore: up to date";
    if (count == 1) return "HowlStore: 1 update available";
    return QString("HowlStore: %1 updates available").arg(count);
}

// Restarts `settle` whenever pacman's database folder or the file Flatpak touches after each change (system and user
// installs) changes.
static void watchInstalledPackages(QFileSystemWatcher &installed, QTimer &settle) {
    for (const QString &path : {QString("/var/lib/pacman/local"), QString("/var/lib/flatpak/.changed"), QDir::homePath() + "/.local/share/flatpak/.changed"})
        if (QFile::exists(path)) installed.addPath(path);
    QObject::connect(&installed, &QFileSystemWatcher::directoryChanged, [&settle] { settle.start(); });
    QObject::connect(&installed, &QFileSystemWatcher::fileChanged, [&settle] { settle.start(); });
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
        tray.setToolTip(updateCountText(check.readLine().trimmed().toInt()));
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
    watchInstalledPackages(installed, settle);
    return app.exec();
}
