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

// ---- networks ----

// A range of IPv4 addresses, like 10.5.0.0/16, and where it comes from.
struct Range {
    quint32 first = 0;
    int size = 32;
    QString from;
    static quint32 mask(int size) { return size ? ~quint32(0) << (32 - size) : 0; }
    bool overlaps(const Range &o) const { return ((first ^ o.first) & mask(qMin(size, o.size))) == 0; }
    QString text() const { return QString("%1.%2.%3.%4/%5").arg(first >> 24).arg(first >> 16 & 255).arg(first >> 8 & 255).arg(first & 255).arg(size); }
};

inline std::optional<quint32> parseAddress(const QString &text) {
    const auto parts = text.split('.');
    quint32 out = 0;
    for (const auto &p : parts) {
        bool ok = false;
        const auto n = p.toUInt(&ok);
        if (!ok || n > 255 || p.size() > 3) return {};
        out = out << 8 | n;
    }
    return parts.size() == 4 ? std::optional(out) : std::nullopt;
}

inline std::optional<Range> parseRange(const QString &text) {
    const auto address = parseAddress(text.section('/', 0, 0));
    bool ok = false;
    const int size = text.section('/', 1).toInt(&ok);
    if (!address || !ok || size < 0 || size > 32) return {};
    return Range{*address & Range::mask(size), size, {}};
}

// The ranges this computer has a way to, such as its Wi-Fi and its VPN. Reads /proc/net/route of Linux, `netstat -rn -f inet`
// of macOS and `route print -4` of Windows. Leaves out the way to everywhere, also when a VPN splits it into halves,
// and what container tools made themselves.
inline QList<Range> routesIn(const QString &text) {
    static const QRegularExpression linuxLine(R"(^(\S+)\t([0-9A-F]{8})\t[0-9A-F]{8}\t(?:\d+\t){4}([0-9A-F]{8}))");
    static const QRegularExpression windowsLine(R"(^\s*([\d.]+)\s+([\d.]+)\s+\S+\s+([\d.]+))"), macLine(R"(^(\d+(?:\.\d+){0,3})(?:/(\d+))?\s+\S+\s+\S+\s+(\S+))");
    static const QRegularExpression ours("^(cr8-|c8v|br-|docker|veth)");
    const auto sizeOf = [](quint32 mask) { // -1: no mask at all
        const int n = qPopulationCount(mask);
        return mask == Range::mask(n) ? n : -1;
    };
    QList<Range> out;
    for (const auto &line : text.split('\n')) {
        std::optional<Range> r;
        if (const auto l = linuxLine.match(line); l.hasMatch()) {
            if (l.captured(1).contains(ours)) continue;
            r = Range{qbswap(l.captured(2).toUInt(nullptr, 16)), sizeOf(qbswap(l.captured(3).toUInt(nullptr, 16))), l.captured(1)};
        } else if (const auto w = windowsLine.match(line); w.hasMatch() && parseAddress(w.captured(1)) && parseAddress(w.captured(2)) && sizeOf(*parseAddress(w.captured(2))) >= 0) {
            r = Range{*parseAddress(w.captured(1)), sizeOf(*parseAddress(w.captured(2))), w.captured(3)};
        } else if (const auto m = macLine.match(line); m.hasMatch()) {
            // "192.168.1" is short for 192.168.1.0/24, and "10/8" for 10.0.0.0/8.
            auto parts = m.captured(1).split('.');
            const int size = m.captured(2).isEmpty() ? int(parts.size()) * 8 : m.captured(2).toInt();
            while (parts.size() < 4) parts << "0";
            if (const auto a = parseAddress(parts.join('.')); a && size <= 32) r = Range{*a, size, m.captured(3)};
        }
        const auto top = r ? r->first >> 24 : 0;
        if (!r || r->size < 8 || top == 0 || top == 127 || top >= 224 || r->first >> 16 == 0xa9fe) continue;
        r->first &= Range::mask(r->size);
        out << *r;
    }
    return out;
}

// The first range nobody uses, from the same ones and in the same order as the engine.
inline QString freeRange(const QList<Range> &used) {
    for (const quint32 start : {0x0ad20000u, 0xac1f0000u, 0xc0a80000u}) {
        for (quint32 n = 0; n < 256; n++) {
            const Range r{start + (n << 8), 24, {}};
            if (std::none_of(used.begin(), used.end(), [&](const Range &u) { return u.overlaps(r); })) return r.text();
        }
    }
    return {};
}

// The ports programs listen on, from a container's /proc/net/tcp and tcp6, and whether others can reach them:
// what listens on 127.0.0.1 only hears its own container.
inline QMap<int, bool> listenersIn(const QString &text) {
    static const QRegularExpression form(R"(^\s*\d+: ([0-9A-F]{8}|[0-9A-F]{32}):([0-9A-F]{4}) [0-9A-F]+:[0-9A-F]{4} 0A )", QRegularExpression::MultilineOption);
    QMap<int, bool> out;
    for (auto it = form.globalMatch(text); it.hasNext();) {
        const auto m = it.next();
        const QString ip = m.captured(1);
        if (ip == "0B00007F") continue; // answers questions about names, and belongs to the engine
        const bool inside = ip == "00000000000000000000000001000000" || (ip.endsWith("7F") && (ip.size() == 8 || ip.startsWith("0000000000000000FFFF0000")));
        out[m.captured(2).toInt(nullptr, 16)] |= !inside;
    }
    return out;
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

// The logs of several containers as one. Every line comes with its time in front, always equally long.
class LogMerge {
public:
    struct Line {
        QString time, from, text;
    };
    void add(const QString &from, const QString &more) {
        auto &s = sources[from];
        s.part += more;
        for (qsizetype end; (end = s.part.indexOf('\n')) >= 0; s.part.remove(0, end + 1)) {
            const auto line = QStringView(s.part).first(end);
            const auto gap = line.indexOf(' ');
            const QString time = line.first(qMax<qsizetype>(gap, 0)).toString();
            // After a restart the log is asked for again, from about where it ended.
            if (time <= s.old) continue;
            s.last = qMax(s.last, time);
            waiting << Line{time, from, line.sliced(gap + 1).toString()};
        }
    }
    // The connection ended. What was already seen does not come again with the next one.
    void again(const QString &from) {
        auto &s = sources[from];
        s.part.clear();
        s.old = s.last;
    }
    QString last(const QString &from) const { return sources.value(from).last; }
    QList<Line> take() {
        std::stable_sort(waiting.begin(), waiting.end(), [](const Line &a, const Line &b) { return a.time < b.time; });
        return std::exchange(waiting, {});
    }
    void clear() { sources.clear(), waiting.clear(); }

private:
    struct Source {
        QString part, last, old;
    };
    QHash<QString, Source> sources;
    QList<Line> waiting;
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
