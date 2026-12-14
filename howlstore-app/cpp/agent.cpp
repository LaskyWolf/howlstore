#include "agent.h"
#include <PolkitQt1/ActionDescription>
#include <PolkitQt1/Authority>
#include <PolkitQt1/Details>
#include <unistd.h>
#include <pwd.h>

RootAgent::RootAgent(QObject *parent) : PolkitQt1::Agent::Listener(parent) {}

// The person's own account when polkit accepts it, else the first user it names (root on some systems).
static PolkitQt1::Identity pickIdentity(const PolkitQt1::Identity::List &identities) {
    const passwd *me = getpwuid(getuid());
    const QString mine = me ? QString("unix-user:") + QString::fromLocal8Bit(me->pw_name) : QString();
    for (const auto &identity : identities)
        if (identity.toString() == mine) return identity;
    for (const auto &identity : identities)
        if (identity.toString().startsWith("unix-user:")) return identity;
    return identities.isEmpty() ? PolkitQt1::Identity() : identities.first();
}

void RootAgent::initiateAuthentication(const QString &actionId, const QString &message, const QString &, const PolkitQt1::Details &,
                                       const QString &cookie, const PolkitQt1::Identity::List &identities, PolkitQt1::Agent::AsyncResult *result) {
    if (m_result) {  // One request at a time, as the desktop's agent does
        result->setError("Another authentication is in progress.");
        result->setCompleted();
        return;
    }
    m_result = result;
    m_cookie = cookie;
    m_actionId = actionId;
    m_message = message;
    m_identity = pickIdentity(identities);
    m_user = m_identity.toString().section(':', 1);
    m_description.clear();
    for (const auto &action : PolkitQt1::Authority::instance()->enumerateActionsSync())
        if (action.actionId() == actionId) m_description = action.description();
    m_error.clear();
    m_cancelled = false;
    startSession();
}

void RootAgent::startSession() {
    if (m_session) m_session->deleteLater();
    m_prompt.clear();
    m_info.clear();
    m_echo = false;
    m_checking = true;  // Until PAM asks something; a fingerprint reader only shows info
    m_answered = false;
    auto *session = new PolkitQt1::Agent::Session(m_identity, m_cookie, m_result, this);
    m_session = session;
    watchSession(session);
    Q_EMIT changed();
    session->initiate();
}

// PAM may ask several things in turn (a password, then a one-time code), show text, or report errors. Signals from a
// session that was replaced are ignored.
void RootAgent::watchSession(PolkitQt1::Agent::Session *session) {
    connect(session, &PolkitQt1::Agent::Session::request, this, [this, session](const QString &request, bool echo) {
        if (session != m_session) return;
        m_prompt = request.trimmed();
        m_echo = echo;
        m_checking = false;
        Q_EMIT changed();
    });
    connect(session, &PolkitQt1::Agent::Session::showInfo, this, [this, session](const QString &text) {
        if (session != m_session) return;
        m_info = text;
        Q_EMIT changed();
    });
    connect(session, &PolkitQt1::Agent::Session::showError, this, [this, session](const QString &text) {
        if (session != m_session) return;
        m_error = text;
        Q_EMIT changed();
    });
    connect(session, &PolkitQt1::Agent::Session::completed, this, [this, session](bool gained) {
        if (session == m_session) sessionCompleted(gained);
    });
}

void RootAgent::sessionCompleted(bool gained) {
    // Ended without an answer from the person (no helper, a fingerprint that timed out): stop rather than loop
    if (gained || m_cancelled || !m_answered) {
        finish();
        return;
    }
    // Wrong password: ask again with a new session, as the desktop's agent does
    if (m_error.isEmpty()) m_error = QStringLiteral("That didn't work. Try again.");
    startSession();
}

void RootAgent::respond(QObject *field) {
    if (!m_session || !field) return;
    QString text = field->property("text").toString();
    field->setProperty("text", QString());  // Now this copy is the only one: overwrite it in place
    m_error.clear();
    m_checking = true;
    m_answered = true;
    Q_EMIT changed();
    m_session->setResponse(text);
    text.fill(QChar(0));
    text.clear();
}

void RootAgent::cancel() {
    if (!m_result) return;
    m_cancelled = true;
    if (m_session) m_session->cancel();
    finish();
}

void RootAgent::finish() {
    // Not authorized unless the session said so: pkexec then ends with 126 and the store cancels what waited
    if (m_result) m_result->setCompleted();
    if (m_session) m_session->deleteLater();
    m_session = nullptr;
    m_result = nullptr;
    m_prompt.clear();
    m_info.clear();
    m_error.clear();
    m_checking = false;
    Q_EMIT changed();
}

bool RootAgent::initiateAuthenticationFinish() { return true; }

void RootAgent::cancelAuthentication() { cancel(); }
