// HowlStore's own polkit agent. It is registered only for the store's process, so polkit asks it when the store itself
// runs pkexec (the unlock), and every other program keeps the desktop's agent. QML shows the request in the job window.
#pragma once
#include <PolkitQt1/Agent/Listener>
#include <PolkitQt1/Agent/Session>
#include <PolkitQt1/Identity>
#include <QPointer>

class RootAgent : public PolkitQt1::Agent::Listener {
    Q_OBJECT
    Q_PROPERTY(bool active READ active NOTIFY changed)
    Q_PROPERTY(bool checking READ checking NOTIFY changed)
    Q_PROPERTY(QString actionId READ actionId NOTIFY changed)
    Q_PROPERTY(QString description READ description NOTIFY changed)
    Q_PROPERTY(QString message READ message NOTIFY changed)
    Q_PROPERTY(QString user READ user NOTIFY changed)
    Q_PROPERTY(QString prompt READ prompt NOTIFY changed)
    Q_PROPERTY(bool echo READ echo NOTIFY changed)
    Q_PROPERTY(QString info READ info NOTIFY changed)
    Q_PROPERTY(QString error READ error NOTIFY changed)

public:
    explicit RootAgent(QObject *parent = nullptr);
    bool active() const { return m_result != nullptr; }
    bool checking() const { return m_checking; }
    QString actionId() const { return m_actionId; }
    QString description() const { return m_description; }
    QString message() const { return m_message; }
    QString user() const { return m_user; }
    QString prompt() const { return m_prompt; }
    bool echo() const { return m_echo; }
    QString info() const { return m_info; }
    QString error() const { return m_error; }

    // Reads the text of `field` (a TextField) through its `text` property, empties the field and answers the request with
    // it. No QML or JavaScript code copies the text; Qt itself keeps copies HowlStore cannot wipe.
    Q_INVOKABLE void respond(QObject *field);
    Q_INVOKABLE void cancel();

Q_SIGNALS:
    void changed();

public Q_SLOTS:
    void initiateAuthentication(const QString &actionId, const QString &message, const QString &iconName, const PolkitQt1::Details &details,
                                const QString &cookie, const PolkitQt1::Identity::List &identities, PolkitQt1::Agent::AsyncResult *result) override;
    bool initiateAuthenticationFinish() override;
    void cancelAuthentication() override;

private:
    void startSession();
    void watchSession(PolkitQt1::Agent::Session *session);
    void sessionCompleted(bool gained);
    void finish();

    QPointer<PolkitQt1::Agent::Session> m_session;
    PolkitQt1::Agent::AsyncResult *m_result = nullptr;
    PolkitQt1::Identity m_identity;
    QString m_cookie, m_actionId, m_description, m_message, m_user, m_prompt, m_info, m_error;
    bool m_echo = false, m_checking = false, m_cancelled = false, m_answered = false;
};
