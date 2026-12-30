// The parts of the window that only turn data into other data.
#pragma once
#include <QtCore>
#include <optional>

inline QString sizeText(double n) {
    return n >= 1e9 ? QString::number(n / 1e9, 'f', 2) + " GB" : QString::number(n / 1e6, 'f', n >= 1e7 ? 0 : 1) + " MB";
}

// Single files are often too small for sizeText.
inline QString fileSize(double n) { return n < 1000 ? QString("%1 B").arg(n) : n < 1e6 ? QString::number(n / 1e3, 'f', n < 1e4 ? 1 : 0) + " KB" : sizeText(n); }

inline QString nameOf(const QJsonObject &c) {
    const QString name = c["Names"][0].toString();
    return name.isEmpty() ? c["Id"].toString().left(12) : name.mid(name.startsWith('/'));
}

inline QString stateOf(const QJsonObject &c) {
    const QString state = c["State"].toString(), status = c["Status"].toString();
    if (state == "running") {
        if (status.contains("(unhealthy)")) return "Unhealthy";
        if (status.contains("(health: starting)")) return "Starting";
        return status.contains("(healthy)") ? "Healthy" : "Running";
    }
    if (state == "restarting") return "Restarting";
    if (state == "paused") return "Paused";
    const auto code = QRegularExpression(R"(Exited \((\d+)\))").match(status).captured(1);
    // 137 and 143 are what a normal stop leaves behind.
    return code.isEmpty() || code == "0" || code == "137" || code == "143" ? "Stopped" : "Failed, exit code " + code;
}

// "Up 2 hours (healthy)" and "Exited (0) 3 days ago" without what the state already says.
inline QString sinceOf(const QJsonObject &c) {
    static const QRegularExpression form(R"(^(?:Up|Exited \(\d+\)|Restarting \(\d+\)) (.*?)(?: \(.*\))?$)");
    return form.match(c["Status"].toString()).captured(1);
}

inline QString ago(qint64 seconds) {
    const std::pair<qint64, const char *> units[]{{31536000, "year"}, {2592000, "month"}, {604800, "week"}, {86400, "day"}, {3600, "hour"}, {60, "minute"}};
    for (const auto &[length, name] : units) {
        if (const qint64 n = seconds / length) return QString("%1 %2%3 ago").arg(n).arg(name, n == 1 ? "" : "s");
    }
    return "just now";
}

inline QString plural(qsizetype n, const QString &word) { return QString("%1 %2%3").arg(n).arg(word, n == 1 ? "" : "s"); }

struct Port {
    QString ip, host, inside; // inside is like 80/tcp
};

// Reads 8080:80, 0.0.0.0:8080:80, [::1]:8080:80, 8000-8010:80 or 53:53/udp.
inline std::optional<Port> parsePort(const QString &text) {
    static const QRegularExpression form(R"(^(?:([\d.]+|\[[\da-fA-F:]+\]):)?(\d+(?:-\d+)?):(\d+)(?:/(tcp|udp))?$)");
    const auto m = form.match(text);
    if (!m.hasMatch()) return {};
    return Port{m.captured(1).isEmpty() ? "127.0.0.1" : m.captured(1).remove('[').remove(']'), m.captured(2), m.captured(3) + '/' + (m.captured(4).isEmpty() ? "tcp" : m.captured(4))};
}

using PairList = QList<std::pair<QString, QString>>;

// What the fields for changing a container start with.
struct Current {
    PairList ports, env, folders;
    QString everyone = "0.0.0.0"; // how this container says "from every computer"
    bool open = false; // its ports are for every computer
};

inline Current currentOf(const QJsonObject &c, const QJsonArray &imageEnv) {
    Current now;
    const auto host = c["HostConfig"];
    const auto bindings = (host["PublishAllPorts"].toBool() ? c["NetworkSettings"]["Ports"] : host["PortBindings"]).toObject();
    const auto isOpen = [](const QString &ip) { return ip.isEmpty() || ip == "0.0.0.0" || ip == "::"; };
    for (const QJsonValue list : bindings) {
        for (const QJsonValue b : list.toArray()) if (const QString ip = b["HostIp"].toString(); isOpen(ip)) now.open = true, now.everyone = ip;
    }
    for (auto it = bindings.begin(); it != bindings.end(); ++it) {
        for (const QJsonValue b : it.value().toArray()) {
            const QString ip = b["HostIp"].toString(), port = b["HostPort"].toString("0");
            const bool usual = now.open ? ip == now.everyone : ip == "127.0.0.1";
            const QString from = usual ? QString() : ip.isEmpty() ? "0.0.0.0:" : (ip.contains(':') ? '[' + ip + ']' : ip) + ':';
            now.ports << std::pair(from + (port.isEmpty() ? "0" : port), it.key().endsWith("/tcp") ? it.key().chopped(4) : it.key());
        }
    }
    // The image's own variables stay whatever is saved, so only the others are worth showing.
    for (const QJsonValue e : c["Config"]["Env"].toArray()) {
        if (!imageEnv.contains(e)) now.env << std::pair(e.toString().section('=', 0, 0), e.toString().section('=', 1));
    }
    const auto nameless = c["Config"]["Volumes"].toObject();
    for (const QJsonValue m : c["Mounts"].toArray()) {
        const QString type = m["Type"].toString(), inside = m["Destination"].toString();
        if ((type != "bind" && type != "volume") || nameless.contains(inside)) continue;
        now.folders << std::pair((type == "volume" ? m["Name"] : m["Source"]).toString(), inside + (m["RW"].toBool(true) ? "" : ":ro"));
    }
    return now;
}

// Turns the engine's log stream into text. Without a terminal, every chunk has an 8-byte header ending in its length.
class LogReader {
public:
    explicit LogReader(bool tty) : tty(tty) {}
    QString read(const QByteArray &data) {
        QString out;
        if (tty) {
            out = decode(data);
        } else {
            rest += data;
            qsizetype at = 0;
            while (rest.size() - at >= 8) {
                const qsizetype n = qFromBigEndian<quint32>(rest.constData() + at + 4);
                if (rest.size() - at - 8 < n) break;
                out += decode(QByteArrayView(rest).sliced(at + 8, n));
                at += 8 + n;
            }
            rest.remove(0, at);
        }
        static const QRegularExpression control(R"(\x1b\[[\d;?]*[A-Za-z]|\r)");
        return out.remove(control);
    }

private:
    bool tty;
    QByteArray rest;
    QStringDecoder decode{QStringDecoder::Utf8};
};

// Processor use in percent, where 100 is one full processor.
inline double cpuPercent(const QJsonObject &s) {
    const auto now = s["cpu_stats"], before = s["precpu_stats"];
    const double used = now["cpu_usage"]["total_usage"].toDouble() - before["cpu_usage"]["total_usage"].toDouble();
    const double windows = s["num_procs"].toDouble(); // only set there; the time is in units of 100 ns
    const double span = windows > 0 ? QDateTime::fromString(s["preread"].toString(), Qt::ISODateWithMs).msecsTo(QDateTime::fromString(s["read"].toString(), Qt::ISODateWithMs)) * 1e4 * windows
                                    : now["system_cpu_usage"].toDouble() - before["system_cpu_usage"].toDouble();
    return span > 0 ? used / span * 100 * (windows > 0 ? 1 : now["online_cpus"].toDouble(1)) : 0;
}

inline double memoryUsed(const QJsonObject &s) {
    const auto m = s["memory_stats"];
    const auto windows = m["privateworkingset"];
    return windows.isDouble() ? windows.toDouble() : qMax(0.0, m["usage"].toDouble() - m["stats"]["inactive_file"].toDouble());
}
