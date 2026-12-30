// The containers as a map: who talks to whom, and what flows right now. It shows what the list of containers knows,
// and selecting here selects there, so the details below and every command work the same.
#pragma once
#include "look.h"

class Map : public QWidget {
public:
    using Pair = std::pair<QString, QString>; // who opens the connection, and to whom
    Map(List *list, const QHash<QString, Row *> &rows) : list(list), rows(rows) {
        setMouseTracking(true);
        setAttribute(Qt::WA_OpaquePaintEvent);
        setAccessibleName("Map of the containers");
        // Only the places with dots are drawn again, because copying the whole picture 20 times a second is work.
        connect(&tick, &QTimer::timeout, this, [this] { update(dots); });
        connect(list, &QTreeWidget::itemSelectionChanged, this, [this] { changed(); });
        clock.start();
    }

    // Something about the containers is new, so the still part of the picture is drawn again.
    void changed() {
        still = {};
        update();
    }

    // Shows one project, and all of it.
    void only(const QString &name) {
        project = name;
        moved = false;
        changed();
    }

    void know(const QList<Pair> &needs) {
        for (auto &f : flows) f.needed = false;
        for (const auto &n : needs) flows[n].needed = true;
        flows.removeIf([this](auto it) { return !rows.contains(it.key().first) || !rows.contains(it.key().second) || !(it->needed || it->open); });
        bool fresh = false;
        for (const auto &id : rows.keys()) fresh |= !places.contains(id);
        places.removeIf([this](auto it) { return !rows.contains(it.key()); });
        if (fresh) arrange();
        changed();
    }

    // Every connection: who opened it, from where, to whom, which port, and the bytes sent and received so far.
    void traffic(const QJsonArray &all) {
        const double span = qMax(0.5, since.isValid() ? since.restart() / 1000.0 : (since.start(), 0.0));
        QHash<QString, std::pair<double, double>> now;
        QMap<Pair, std::pair<double, double>> went;
        const auto before = flows.size();
        for (auto &f : flows) f.open = 0, f.ports.clear();
        for (const auto &v : all) {
            const auto c = v.toArray();
            const Pair ends(c[0].toString(), c[2].toString());
            if (!rows.contains(ends.first) || !rows.contains(ends.second)) continue;
            const QString port = QString::number(c[3].toInt()), key = c[1].toString() + '>' + ends.second + port;
            const std::pair bytes(c[4].toDouble(), c[5].toDouble());
            auto &f = flows[ends];
            f.open++;
            f.ports << port;
            now[key] = bytes;
            if (!counted) continue; // the first time, it is not known when the bytes went
            const auto old = seen.value(key);
            // One that came and went in between has no counters any more, but something was said.
            const double least = seen.contains(key) || bytes.first + bytes.second > 0 ? 0 : 1;
            went[ends].first += qMax(least, bytes.first - old.first);
            went[ends].second += qMax(least, bytes.second - old.second);
        }
        seen = now;
        counted = true;
        for (auto it = flows.begin(); it != flows.end(); ++it) {
            const auto m = went.value(it.key());
            it->out = (m.first / span + it->lastOut) / 2, it->lastOut = m.first / span; // the last two answers, so that it does not flicker
            it->in = (m.second / span + it->lastIn) / 2, it->lastIn = m.second / span;
        }
        mute = false;
        if (flows.size() != before && !moved) arrange();
        changed();
    }
    // The engine did not answer that. Without an end, it never will.
    void silent(bool never) {
        mute = never;
        counted = false;
        for (auto &f : flows) f.open = 0, f.out = f.in = f.lastOut = f.lastIn = 0;
        changed();
    }

protected:
    void paintEvent(QPaintEvent *) override {
        if (!moved) fit();
        const double ratio = devicePixelRatioF();
        if (still.size() != size() * ratio) {
            still = QPixmap(size() * ratio);
            still.setDevicePixelRatio(ratio);
            still.fill(Colors::now().surface);
            QPainter p(&still);
            drawStill(&p);
        }
        QPainter p(this);
        p.drawPixmap(0, 0, still);
        p.setRenderHint(QPainter::Antialiasing);
        p.setTransform(view);
        p.setPen(Qt::NoPen);
        const auto c = Colors::now();
        const bool moves = motion(1);
        bool any = false;
        QRegion next;
        for (auto it = flows.cbegin(); it != flows.cend(); ++it) {
            if (!visible(it.key())) continue;
            const auto line = curve(it.key());
            const double length = QLineF(line[0], line[3]).length() + 1;
            for (const bool out : {true, false}) {
                const double rate = out ? it->out : it->in;
                if (rate <= 0) continue;
                any = true;
                const int many = qBound(1, int(std::log10(rate + 1)), 6);
                p.setBrush(out ? c.link : c.green);
                for (int i = 0; i < many; i++) {
                    const double t = std::fmod((moves ? clock.elapsed() * 0.09 / length : 0.25) + double(i) / many, 1);
                    const QPointF at = on(line, out ? t : 1 - t) + QPointF(0, out ? -2.5 : 2.5);
                    if (!nodeAt(at).isEmpty()) continue;
                    p.drawEllipse(at, 2.6, 2.6);
                    // Large enough for where it is the next time.
                    const double far = 7 * view.m11() + 3;
                    const QPointF spot = view.map(at);
                    next += QRectF(spot.x() - far, spot.y() - far, far * 2, far * 2).toAlignedRect();
                }
            }
        }
        dots = next;
        const int every = isActiveWindow() ? 45 : 125; // slower while someone works in another program
        if (any && moves && (!tick.isActive() || tick.interval() != every)) tick.start(every);
        if (!any) tick.stop();
    }
    void hideEvent(QHideEvent *) override { tick.stop(); }
    void changeEvent(QEvent *e) override {
        if (e->type() == QEvent::PaletteChange) changed();
    }

    void mousePressEvent(QMouseEvent *e) override {
        if (e->button() != Qt::LeftButton) return;
        const QPointF at = view.inverted().map(e->position());
        held = nodeAt(at);
        from = e->position();
        dragged = false;
        if (!held.isEmpty() && button(held).contains(at)) {
            const auto can = rows[held]->data(6, List::Buttons).toStringList();
            if (!can.isEmpty()) list->hit(rows[held], can.last().section('|', 0, 0));
            held.clear();
            dragged = true;
        }
    }
    void mouseMoveEvent(QMouseEvent *e) override {
        const QPointF by = e->position() - from;
        if (e->buttons() & Qt::LeftButton) {
            if (!dragged && by.manhattanLength() < QApplication::startDragDistance()) return;
            dragged = moved = true;
            from = e->position();
            if (held.isEmpty()) view *= QTransform::fromTranslate(by.x(), by.y());
            else if (places.contains(held)) places[held] += by / view.m11();
            return changed();
        }
        const QPointF at = view.inverted().map(e->position());
        const QString node = nodeAt(at);
        const Pair line = node.isEmpty() ? lineAt(at) : Pair();
        setCursor(node.isEmpty() ? Qt::ArrowCursor : Qt::PointingHandCursor);
        if (node != over || line != overLine) over = node, overLine = line, changed();
    }
    void mouseReleaseEvent(QMouseEvent *e) override {
        if (e->button() != Qt::LeftButton) return;
        if (dragged) {
            if (visible(held)) put[nameOf(held)] = places[held], QSettings().setValue("map", put);
            return;
        }
        auto *row = rows.value(held);
        const bool more = e->modifiers() & Qt::ControlModifier;
        if (!more) list->clearSelection();
        if (row) row->setSelected(!more || !row->isSelected());
    }
    void mouseDoubleClickEvent(QMouseEvent *e) override {
        if (!nodeAt(view.inverted().map(e->position())).isEmpty()) return;
        moved = false; // all of it again
        changed();
    }
    void leaveEvent(QEvent *) override {
        over.clear();
        overLine = {};
        changed();
    }
    void wheelEvent(QWheelEvent *e) override {
        const QPointF by = e->pixelDelta().isNull() ? QPointF(e->angleDelta()) / 2 : QPointF(e->pixelDelta());
        // Two fingers move the map; a wheel, which has no pixels to tell, makes it larger or smaller.
        if (e->pixelDelta().isNull() || e->modifiers() & Qt::ControlModifier) return zoom(std::exp(by.y() / 300), e->position());
        moved = true;
        view *= QTransform::fromTranslate(by.x(), by.y());
        changed();
    }
    bool event(QEvent *e) override {
        if (e->type() == QEvent::NativeGesture) {
            auto *g = static_cast<QNativeGestureEvent *>(e);
            if (g->gestureType() == Qt::ZoomNativeGesture) return zoom(1 + g->value(), g->position()), true;
        }
        return QWidget::event(e);
    }

private:
    struct Flow {
        bool needed = false; // by the compose file
        int open = 0;
        QSet<QString> ports;
        double out = 0, in = 0, lastOut = 0, lastIn = 0; // bytes a second
    };
    using Curve = std::array<QPointF, 4>;
    static constexpr double W = 196, H = 74;

    List *list;
    const QHash<QString, Row *> &rows;
    QMap<Pair, Flow> flows;
    QHash<QString, QPointF> places; // the middle of each container
    QHash<QString, std::pair<double, double>> seen;
    QElapsedTimer clock, since;
    QTimer tick;
    QPixmap still;
    QRegion dots;
    QTransform view;
    QString project, held, over;
    Pair overLine;
    QPointF from;
    bool moved = false, dragged = false, counted = false, mute = false;

    QVariantMap put = QSettings().value("map").toMap(); // where someone moved a container, by name, because a new version has another id

    QString nameOf(const QString &id) const { return (rows[id]->parent() ? rows[id]->parent()->text(0) : QString()) + '/' + rows[id]->text(0); }
    QRectF box(const QString &id) const { return QRectF(places[id] - QPointF(W / 2, H / 2), QSizeF(W, H)); }
    QRectF button(const QString &id) const { return QRectF(box(id).right() - 32, box(id).top() + 7, 26, 26); }
    bool visible(const QString &id) const { return rows.contains(id) && places.contains(id) && !rows[id]->isHidden() && rows[id]->parent() && rows[id]->parent()->text(0) == project; }
    bool visible(const Pair &p) const { return visible(p.first) && visible(p.second); }
    QString nodeAt(const QPointF &at) const {
        for (auto it = places.cbegin(); it != places.cend(); ++it) if (visible(it.key()) && box(it.key()).contains(at)) return it.key();
        return {};
    }
    Pair lineAt(const QPointF &at) const {
        for (auto it = flows.cbegin(); it != flows.cend(); ++it) {
            if (!visible(it.key())) continue;
            const auto line = curve(it.key());
            for (double t = 0; t <= 1; t += 0.02) if (QLineF(on(line, t), at).length() < 8) return it.key();
        }
        return {};
    }

    Curve curve(const Pair &ends) const {
        const QPointF a = places[ends.first], b = places[ends.second];
        const double wide = std::abs(b.x() - a.x()), way = b.x() < a.x() ? -1 : 1, lane = way * 8;
        // Above each other: around the right side.
        if (wide < W) return {a + QPointF(W / 2, 0), a + QPointF(W / 2 + 70, 0), b + QPointF(W / 2 + 70, 0), b + QPointF(W / 2, 0)};
        const QPointF start = a + QPointF(way * W / 2, lane), end = b + QPointF(-way * W / 2, lane), pull(way * qMax(30.0, (wide - W) / 2), 0);
        return {start, start + pull, end - pull, end};
    }
    static QPointF on(const Curve &c, double t) {
        const double u = 1 - t;
        return c[0] * (u * u * u) + c[1] * (3 * u * u * t) + c[2] * (3 * u * t * t) + c[3] * (t * t * t);
    }

    // Callers on the left, what they need on the right, and one project below the other.
    void arrange() {
        QMap<QString, QStringList> groups;
        for (auto [id, row] : rows.asKeyValueRange()) groups[row->parent() ? row->parent()->text(0) : QString()] << id;
        places.clear();
        double top = 0;
        for (auto &ids : groups) {
            std::sort(ids.begin(), ids.end(), [this](const QString &a, const QString &b) { return rows[a]->text(0) < rows[b]->text(0); });
            QHash<QString, int> depth;
            for (qsizetype round = 0; round < ids.size(); round++) { // so a circle ends too
                for (auto it = flows.cbegin(); it != flows.cend(); ++it) {
                    if (ids.contains(it.key().first) && ids.contains(it.key().second)) depth[it.key().first] = qMin(int(ids.size()), qMax(depth[it.key().first], depth[it.key().second] + 1));
                }
            }
            QMap<int, QStringList> columns;
            int alone = 0; // those without a project stand in rows of four
            for (const auto &id : std::as_const(ids)) columns[rows[id]->parent() ? -depth.value(id) : int(alone++ % 4)] << id;
            qsizetype most = 0;
            for (const auto &column : std::as_const(columns)) most = qMax(most, column.size());
            double x = 0;
            for (auto &column : columns) {
                // Next to those that call it, so that few lines cross.
                QHash<QString, double> wish;
                for (const auto &id : std::as_const(column)) {
                    double sum = 0, n = 0;
                    for (auto it = flows.cbegin(); it != flows.cend(); ++it) if (it.key().second == id && places.contains(it.key().first)) sum += places[it.key().first].y(), n++;
                    wish[id] = n ? sum / n : 1e9;
                }
                std::stable_sort(column.begin(), column.end(), [&](const QString &a, const QString &b) { return wish[a] < wish[b]; });
                for (qsizetype i = 0; i < column.size(); i++) places[column[i]] = {x, top + (most - column.size()) * (H + 34) / 2 + i * (H + 34)};
                x += W + 170;
            }
            top += most * (H + 34) + 60;
        }
        for (auto [id, place] : places.asKeyValueRange()) if (const auto own = put.constFind(nameOf(id)); own != put.cend()) place = own->toPointF();
    }

    void fit() {
        QRectF all;
        for (const auto &id : places.keys()) if (visible(id)) all |= box(id);
        if (all.isEmpty()) return;
        all.adjust(-40, -44, 40, 30);
        const double by = qMin(1.1, qMin(width() / all.width(), (height() - 44) / all.height()));
        const auto now = QTransform::fromTranslate(-all.center().x(), -all.center().y()) * QTransform::fromScale(by, by) * QTransform::fromTranslate(width() / 2.0, height() / 2.0 - 18);
        if (now != view) view = now, still = {};
    }
    void zoom(double by, const QPointF &at) {
        by = qBound(0.2, view.m11() * by, 3.0) / view.m11();
        view *= QTransform::fromTranslate(-at.x(), -at.y()) * QTransform::fromScale(by, by) * QTransform::fromTranslate(at.x(), at.y());
        moved = true;
        changed();
    }

    static QString rate(double n) { return n < 1000 ? QString::number(qRound(n)) + " B/s" : n < 1e6 ? QString::number(n / 1e3, 'f', 1) + " kB/s" : QString::number(n / 1e6, 'f', 1) + " MB/s"; }

    // What the lines and dots mean, along the bottom, in as many rows as it takes.
    void drawLegend(QPainter *p, const Colors &c) const {
        p->resetTransform();
        p->setFont(scaled(font(), 0.92));
        const QFontMetricsF size(p->font());
        QList<std::pair<int, QString>> parts{{0, "Connected right now, the arrow points to who is called"}, {1, "Needs it to start, says the compose file, but no connection is open"}, {2, "Data sent"}, {3, "Data coming back"}};
        if (mute) parts = {parts[1], {4, "This engine cannot say what flows between containers"}};
        QList<QPointF> spots;
        double x = 20, y = 0;
        for (const auto &[kind, text] : std::as_const(parts)) {
            const double wide = size.horizontalAdvance(text) + 34;
            if (x > 20 && x + wide > width() - 12) x = 20, y += 22;
            spots << QPointF(x, y);
            x += wide + 20;
        }
        const double top = height() - y - 36;
        p->fillRect(QRectF(0, top, width(), height() - top), c.surface);
        for (qsizetype i = 0; i < parts.size(); i++) {
            const auto [kind, text] = parts[i];
            const QPointF at = spots[i] + QPointF(0, top + 18);
            p->setPen(QPen(c.dim, 1.4, kind == 1 ? Qt::DashLine : Qt::SolidLine));
            if (kind < 2) p->drawLine(at, at + QPointF(24, 0));
            if (!kind) p->drawPolyline(QPolygonF{at + QPointF(18, -4), at + QPointF(24, 0), at + QPointF(18, 4)});
            if (kind == 2 || kind == 3) {
                p->setPen(Qt::NoPen);
                p->setBrush(kind == 2 ? c.link : c.green);
                p->drawEllipse(at + QPointF(16, 0), 3.5, 3.5);
            }
            p->setPen(c.dim);
            p->drawText(QRectF(at.x() + 32, at.y() - 11, width(), 22), Qt::AlignVCenter, text);
        }
    }

    void drawStill(QPainter *p) const {
        const auto c = Colors::now();
        p->setRenderHint(QPainter::Antialiasing);
        // A quiet grid, so that moving around can be felt.
        const double step = 28 * view.m11();
        if (step > 12) {
            p->setPen(QPen(c.line, 1.5));
            for (double x = std::fmod(view.dx(), step); x < width(); x += step) for (double y = std::fmod(view.dy(), step); y < height(); y += step) p->drawPoint(QPointF(x, y));
        }
        p->setTransform(view);

        QMap<QString, QRectF> frames;
        for (const auto &id : places.keys()) if (visible(id) && rows[id]->parent()) frames[rows[id]->parent()->text(0)] |= box(id);
        for (auto [name, area] : frames.asKeyValueRange()) {
            p->setPen(c.dim);
            p->setFont(scaled(font(), 1, QFont::DemiBold));
            p->drawText(area.topLeft() + QPointF(2, -16), name);
        }

        QList<std::pair<QPointF, QString>> labels;
        for (auto it = flows.cbegin(); it != flows.cend(); ++it) {
            const auto &[a, b] = it.key();
            if (!visible(it.key())) continue;
            const auto line = curve(it.key());
            const bool chosen = it.key() == overLine || over == a || over == b || rows[a]->isSelected() || rows[b]->isSelected();
            const QColor ink = chosen ? faint(c.link, 0.75) : mix(c.text, c.surface, it->open ? 0.68 : 0.8);
            QPainterPath path(line[0]);
            path.cubicTo(line[1], line[2], line[3]);
            p->setBrush(Qt::NoBrush);
            p->setPen(QPen(ink, chosen ? 1.6 : 1.2, it->open ? Qt::SolidLine : Qt::DashLine));
            p->drawPath(path);
            const double way = line[3].x() < line[2].x() ? -1 : 1;
            p->setPen(QPen(ink, 1.4, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
            p->drawPolyline(QPolygonF{line[3] + QPointF(-7 * way, -4), line[3], line[3] + QPointF(-7 * way, 4)});
            if (!chosen) continue;
            auto ports = it->ports.values();
            ports.sort();
            const QString said = it->open ? QString(":%1   → %2   ← %3").arg(ports.join(", :"), rate(it->out), rate(it->in)) : QString("needs %1").arg(rows[b]->text(0));
            labels << std::pair(on(line, 0.5), said);
        }

        for (const auto &id : places.keys()) {
            if (!visible(id)) continue;
            const auto *row = rows[id];
            const QRectF r = box(id);
            const QColor tone = c.of(Tone(row->data(1, List::Pill).toInt()));
            p->setPen(QPen(row->isSelected() ? c.link : id == over ? mix(c.text, c.surface, 0.6) : c.line, row->isSelected() ? 2 : 1));
            p->setBrush(mix(c.surface, c.side, 0.6));
            p->drawRoundedRect(r, 10, 10);
            p->setPen(Qt::NoPen);
            p->setBrush(tone);
            p->drawEllipse(r.topLeft() + QPointF(16, 20), 4, 4);
            const auto put = [&](double y, const QFont &f, const QColor &ink, const QString &text, double less = 0) {
                p->setFont(f);
                p->setPen(ink);
                const double wide = W - 40 - less;
                p->drawText(QRectF(r.left() + 28, r.top() + y, wide, 20), Qt::AlignVCenter, QFontMetricsF(f).elidedText(text, Qt::ElideRight, wide));
            };
            const QString since = row->data(1, List::Sub).toString(), ports = row->text(3);
            put(10, scaled(font(), 1, QFont::DemiBold), c.text, row->text(0), 22);
            put(29, scaled(font(), 0.88), tone, row->text(1) + (since.isEmpty() ? "" : ", " + since));
            const QString use = row->text(4).isEmpty() ? row->data(0, List::Sub).toString() : row->text(4) + "   " + row->text(5) + (ports.isEmpty() ? "" : "   :" + ports);
            put(47, scaled(font(), 0.88), c.dim, use);
            const auto can = row->data(6, List::Buttons).toStringList();
            if (id == over && !can.isEmpty()) drawIcon(p, can.last().section('|', 0, 0), button(id).adjusted(4, 4, -4, -4), c.dim);
        }

        p->setFont(scaled(font(), 0.88, QFont::Medium));
        for (const auto &[at, text] : std::as_const(labels)) {
            QRectF r(0, 0, QFontMetricsF(p->font()).horizontalAdvance(text) + 16, 22);
            r.moveCenter(at - QPointF(0, 18));
            p->setPen(c.line);
            p->setBrush(c.surface);
            p->drawRoundedRect(r, 7, 7);
            p->setPen(c.text);
            p->drawText(r, Qt::AlignCenter, text);
        }
        drawLegend(p, c);
    }
};
