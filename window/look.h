// How the window looks: colours taken from the system's palette, line icons, and the few widgets Qt does not have.
#pragma once
#include "parse.h"
#include <QtWidgets>
#include <algorithm>
#include <functional>

inline QColor mix(const QColor &a, const QColor &b, double share) {
    return QColor::fromRgbF(a.redF() + (b.redF() - a.redF()) * share, a.greenF() + (b.greenF() - a.greenF()) * share, a.blueF() + (b.blueF() - a.blueF()) * share);
}
inline QColor faint(QColor c, double alpha) {
    c.setAlphaF(alpha);
    return c;
}

// What a see-through colour looks like on top of another. Windows 11 and macOS use such colours in their palettes.
inline QColor onto(QColor top, const QColor &below) {
    const double share = top.alphaF();
    top.setAlphaF(1);
    return mix(below, top, share);
}
// Moves a colour towards another until it can be read on this background. People can pick any accent colour, even yellow.
inline QColor readable(QColor c, const QColor &back, const QColor &towards) {
    const auto light = [](const QColor &x) {
        const auto part = [](double v) { return v <= 0.04045 ? v / 12.92 : std::pow((v + 0.055) / 1.055, 2.4); };
        return 0.2126 * part(x.redF()) + 0.7152 * part(x.greenF()) + 0.0722 * part(x.blueF()) + 0.05;
    };
    for (int i = 0; i < 20 && qMax(light(c), light(back)) / qMin(light(c), light(back)) < 4.5; i++) c = mix(c, towards, 0.1);
    return c;
}

enum class Tone { Plain, Good, Wait, Bad, Accent };

struct Colors {
    QColor side, surface, text, dim, line, accent, link, green, amber, red;
    static Colors now() {
        const QPalette p = QApplication::palette();
        Colors c;
        c.side = onto(p.color(QPalette::Window), p.color(QPalette::WindowText).lightness() > 128 ? Qt::black : Qt::white);
        c.surface = onto(p.color(QPalette::Base), c.side);
        c.text = onto(p.color(QPalette::Text), c.surface);
        const bool dark = c.surface.lightness() < 128;
        c.dim = mix(c.text, c.surface, 0.38);
        c.line = mix(c.text, c.surface, 0.87);
        const QColor accent = onto(p.color(QPalette::Accent), c.surface);
        c.accent = readable(accent, Qt::white, Qt::black); // it carries white text
        c.link = readable(accent, c.surface, c.text);
        c.green = dark ? QColor(0x5fce9a) : QColor(0x1b7f52);
        c.amber = dark ? QColor(0xf0b650) : QColor(0x9a5b00);
        c.red = dark ? QColor(0xf58f80) : QColor(0xbd3524);
        return c;
    }
    QColor of(Tone t) const { return t == Tone::Good ? green : t == Tone::Wait ? amber : t == Tone::Bad ? red : t == Tone::Accent ? link : dim; }
};

inline QFont scaled(QFont f, double by, int weight = QFont::Normal) {
    if (f.pointSizeF() > 0) f.setPointSizeF(f.pointSizeF() * by);
    else f.setPixelSize(qRound(f.pixelSize() * by));
    f.setWeight(QFont::Weight(weight));
    return f;
}

// Zero when the desktop asks for no animations.
inline int motion(int ms) { return QApplication::style()->styleHint(QStyle::SH_Widget_Animation_Duration) ? ms : 0; }

// ---- icons ----

// Shapes on a 24 by 24 grid: M, L and C as in SVG, Z closes, E is an ellipse (centre, radii), A an arc (same, then angles), F fills,
// and S fills without an outline.
inline void drawIcon(QPainter *p, const QString &name, const QRectF &box, const QColor &color) {
    static const QHash<QString, QString> shapes{
        {"container", "M12 3L20 7.5L20 16.5L12 21L4 16.5L4 7.5ZM4 7.5L12 12L20 7.5M12 12L12 21"},
        {"heart", "M12 20C7 16 3.5 13 3.5 9C3.5 6.2 5.6 4.5 7.8 4.5C9.6 4.5 11.1 5.5 12 7C12.9 5.5 14.4 4.5 16.2 4.5C18.4 4.5 20.5 6.2 20.5 9C20.5 13 17 16 12 20Z"},
        {"map", "M3.5 6.5L9 4L15 6.5L20.5 4L20.5 17.5L15 20L9 17.5L3.5 20ZM9 4L9 17.5M15 6.5L15 20"},
        {"image", "M12 4L21 9L12 14L3 9ZM3 14L12 19L21 14"},
        {"volume", "E12 6 7.5 3M4.5 6L4.5 18M19.5 6L19.5 18A12 18 7.5 3 180 180A12 12 7.5 3 180 180"},
        {"network", "E12 5.5 2.7 2.7E5.5 18.5 2.7 2.7E18.5 18.5 2.7 2.7M12 8.2L12 12M5.5 15.8L5.5 12L18.5 12L18.5 15.8"},
        {"device", "M12 21L12 5M9.5 7.5L12 3.5L14.5 7.5M12 17L6.5 14L6.5 10.5M12 14.5L17.5 11.5L17.5 8.5FE12 20.5 1.8 1.8E6.5 9.3 1.4 1.4M16 5.7L19 5.7L19 8.5L16 8.5Z"},
        {"lock", "M5.5 11L18.5 11L18.5 20L5.5 20ZM8.5 11L8.5 8A12 8 3.5 3.5 180 -180L15.5 11"},
        {"clean", "M10 5L12 11L18 13L12 15L10 21L8 15L2 13L8 11ZM19 3L19 8M16.5 5.5L21.5 5.5"},
        {"bolt", "M13 3.5L6 13.5L11.5 13.5L10.5 20.5L18 10L12.5 10Z"},
        {"play", "FM8 5L19 12L8 19Z"},
        {"stop", "FM7 7L17 7L17 17L7 17Z"},
        {"restart", "A12 12 7.5 7.5 30 300M19 3.5L19 8.5L14 8.5"},
        {"trash", "M4 7L20 7M9 7L9 4L15 4L15 7M6 7L7 20L17 20L18 7M10 11L10 16M14 11L14 16"},
        {"terminal", "M3.5 5L20.5 5L20.5 19L3.5 19ZM7 9.5L10 12L7 14.5M12.5 15L16.5 15"},
        {"globe", "E12 12 8.5 8.5E12 12 3.5 8.5M3.5 12L20.5 12"},
        {"plus", "M12 5L12 19M5 12L19 12"},
        {"close", "M6.5 6.5L17.5 17.5M17.5 6.5L6.5 17.5"},
        {"search", "E10.5 10.5 6 6M15 15L20 20"},
        {"save", "M12 4L12 15M7.5 10.5L12 15L16.5 10.5M4.5 19.5L19.5 19.5"},
        {"rename", "M4 20L5 15.5L16 4.5L19.5 8L8.5 19ZM13.5 7L17 10.5"},
        {"down", "M7 9.5L12 14.5L17 9.5"},
        {"right", "M9.5 7L14.5 12L9.5 17"},
        {"camera", "M3.5 7.5L8 7.5L9.5 5L14.5 5L16 7.5L20.5 7.5L20.5 18.5L3.5 18.5ZM9 13L10.5 10.5L13.5 10.5L15 13L13.5 15.5L10.5 15.5Z"},
        {"back", "M9 5L4.5 9.5L9 14M4.5 9.5L15 9.5L19.5 13L19.5 15.5L15 19L9 19"},
        {"file", "M6 3.5L14 3.5L18.5 8L18.5 20.5L6 20.5ZM9 11L15.5 11M9 14L15.5 14M9 17L13 17"},
        {"folder", "M3.5 6L10 6L12 8.5L20.5 8.5L20.5 18.5L3.5 18.5Z"},
        {"copy", "M9 9L19 9L19 20L9 20ZM6 15L5 15L5 4L15 4L15 6"},
        {"settings", "M4 7L20 7M4 17L20 17E9 7 2.5 2.5E15 17 2.5 2.5"},
        {"help", "E12 12 8.5 8.5M9.5 10C9.5 6.7 14.5 6.7 14.5 10C14.5 12 12 11.8 12 13.8M12 16.6L12 16.8"},
        {"check", "M6 12.5L10.5 17L18 8"},
        {"github", "SM12 1.5C17.8 1.5 22.5 6.2 22.5 12C22.5 16.51 19.62 20.52 15.35 21.96C14.82 22.07 14.62 21.74 14.62 21.46C14.62 21.11 14.64 19.98 14.64 18.58C14.64 17.59 14.31 16.96 13.93 16.63C16.27 16.37 18.72 15.48 18.72 11.45C18.72 10.29 18.31 9.36 17.64 8.63C17.75 8.36 18.12 7.29 17.54 5.84C17.54 5.84 16.66 5.56 14.65 6.92C13.81 6.68 12.92 6.57 12.03 6.57C11.13 6.57 10.24 6.68 9.4 6.92C7.39 5.57 6.51 5.84 6.51 5.84C5.94 7.29 6.3 8.36 6.41 8.63C5.74 9.36 5.33 10.31 5.33 11.45C5.33 15.46 7.77 16.37 10.11 16.63C9.81 16.9 9.53 17.35 9.44 18.04C8.84 18.31 7.33 18.76 6.38 17.17C6.19 16.86 5.59 16.08 4.77 16.09C3.89 16.11 4.41 16.59 4.78 16.79C5.23 17.04 5.74 17.97 5.86 18.27C6.07 18.86 6.75 19.99 9.39 19.51C9.39 20.39 9.4 21.21 9.4 21.46C9.4 21.74 9.2 22.05 8.68 21.96C4.39 20.53 1.5 16.52 1.5 12C1.5 6.2 6.2 1.5 12 1.5Z"}, // GitHub's own mark
        {"warning", "M12 4L21 20L3 20ZM12 10L12 14.5M12 17L12 17.2"},
    };
    static const QRegularExpression step("([A-Z])([^A-Z]*)");
    QPainterPath path;
    bool fill = false, solid = false;
    for (auto it = step.globalMatch(shapes.value(name)); it.hasNext();) {
        const auto m = it.next();
        QList<double> n;
        for (const auto &t : m.captured(2).split(' ', Qt::SkipEmptyParts)) n << t.toDouble();
        switch (m.captured(1)[0].toLatin1()) {
        case 'M': path.moveTo(n[0], n[1]); break;
        case 'L': path.lineTo(n[0], n[1]); break;
        case 'C': path.cubicTo(n[0], n[1], n[2], n[3], n[4], n[5]); break;
        case 'Z': path.closeSubpath(); break;
        case 'E': path.addEllipse(QPointF(n[0], n[1]), n[2], n[3]); break;
        case 'A': {
            const QRectF r(n[0] - n[2], n[1] - n[3], n[2] * 2, n[3] * 2);
            path.arcMoveTo(r, n[4]);
            path.arcTo(r, n[4], n[5]);
            break;
        }
        case 'S': solid = true; [[fallthrough]];
        case 'F': fill = true; break;
        }
    }
    p->save();
    p->setRenderHint(QPainter::Antialiasing);
    p->translate(box.topLeft());
    p->scale(box.width() / 24, box.height() / 24);
    p->setPen(solid ? QPen(Qt::NoPen) : QPen(color, fill ? 1.5 : 1.8, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    p->setBrush(fill ? QBrush(color) : QBrush(Qt::NoBrush));
    p->drawPath(path);
    p->restore();
}

// For menus and fields. It asks for the colour when it paints, so it follows a change to dark mode.
class LineIcon : public QIconEngine {
public:
    explicit LineIcon(const QString &name) : name(name) {}
    void paint(QPainter *p, const QRect &r, QIcon::Mode mode, QIcon::State) override {
        const auto c = Colors::now();
        drawIcon(p, name, r, mode == QIcon::Disabled ? faint(c.dim, 0.5) : c.dim);
    }
    QPixmap pixmap(const QSize &size, QIcon::Mode mode, QIcon::State state) override {
        QPixmap out(size);
        out.fill(Qt::transparent);
        QPainter p(&out);
        paint(&p, out.rect(), mode, state);
        return out;
    }
    QIconEngine *clone() const override { return new LineIcon(name); }

private:
    QString name;
};
inline QIcon lineIcon(const QString &name) { return QIcon(new LineIcon(name)); }

// The logo, 560 wide and 931 high. The files in the folder logo are made from the same shapes, by logo/make.py.
inline void drawLogo(QPainter *p, const QRectF &box) {
    static const std::pair<bool, const char *> shapes[]{ // blue or white, and its corners
        {true, "280 0 560 159 560 430 525 479 560 499 560 772 280 931 0 772 0 499 54 467 0 436 0 159"},
        {false, "259 46 280 35 515 168 494 180"},
        {false, "216.2 70.6 237.4 59.1 472.6 192.1 451.2 204.2"},
        {false, "173.4 95.2 194.8 83.2 430.2 216.2 408.4 228.4"},
        {false, "130.6 119.8 152.2 107.3 387.8 240.3 365.6 252.6"},
        {false, "87.8 144.4 109.6 131.4 345.4 264.4 322.8 276.8"},
        {false, "45 169 67 155.5 303 288.5 280 301"},
        {false, "30 196 265 328 265 355 30 223"},
        {false, "30 245 265 377 265 404 30 272"},
        {false, "30 294 265 426 265 453 30 321"},
        {false, "30 343 265 475 265 502 30 370"},
        {false, "30 392 265 524 265 551 30 419"},
        {false, "30 534 265 666 265 693 30 561"},
        {false, "30 583 265 715 265 742 30 610"},
        {false, "30 632 265 764 265 791 30 659"},
        {false, "30 681 265 813 265 840 30 708"},
        {false, "30 730 265 862 265 889 30 757"},
        {false, "295 329 530 196 530 421 463 511 530 519 530 755 295 888 295 658 362 568 295 560"},
        {true, "352 362 473 293 473 417 409 504 352 497"},
        {true, "417 575 473 582 473 721 352 790 352 663"},
    };
    const double scale = qMin(box.width() / 560, box.height() / 931);
    p->save();
    p->setRenderHint(QPainter::Antialiasing);
    p->translate(box.center());
    p->scale(scale, scale);
    p->translate(-280, -465.5);
    p->setPen(Qt::NoPen);
    for (const auto &[blue, corners] : shapes) {
        QPolygonF shape;
        const auto n = QString(corners).split(' ');
        for (int i = 0; i + 1 < n.size(); i += 2) shape << QPointF(n[i].toDouble(), n[i + 1].toDouble());
        p->setBrush(blue ? QColor(0x0062f8) : QColor(Qt::white));
        p->drawPolygon(shape);
    }
    p->restore();
}

inline QIcon appIcon() {
    QIcon icon;
    for (const int size : {16, 32, 48, 64, 128, 256}) {
        QPixmap out(size, size);
        out.fill(Qt::transparent);
        QPainter p(&out);
        drawLogo(&p, QRectF(0, 0, size, size));
        p.end();
        icon.addPixmap(out);
    }
    return icon;
}

// ---- buttons ----

class Button : public QPushButton {
public:
    enum Kind { Plain, Primary, Danger, Ghost, Segment, Nav };
    Button(Kind kind, const QString &glyph, const QString &text, const QString &tip = {}) : QPushButton(text), kind(kind), glyph(glyph) {
        setAttribute(Qt::WA_Hover);
        // We paint the whole button. macOS would lay it out as if it had an invisible edge, so that neighbours overlap.
        setAttribute(Qt::WA_LayoutUsesWidgetRect);
        setAttribute(Qt::WA_MacShowFocusRect, false); // for the same reason: its ring would not fit, and we draw our own
        setCursor(Qt::PointingHandCursor);
        setToolTip(tip);
        if (text.isEmpty()) setAccessibleName(tip);
        if (kind == Segment || kind == Nav) setCheckable(true), setAutoExclusive(true);
        setFont(scaled(font(), 1, kind == Primary || kind == Danger ? QFont::DemiBold : QFont::Medium));
        setSizePolicy(kind == Nav ? QSizePolicy::Expanding : QSizePolicy::Fixed, QSizePolicy::Fixed);
    }
    void become(Kind k, const QString &g, const QString &t) {
        kind = k;
        glyph = g;
        setText(t);
        updateGeometry();
        update();
    }
    void setNote(const QString &n) {
        if (note == n) return;
        note = n;
        setAccessibleDescription(n);
        update();
    }
    QSize sizeHint() const override {
        const int h = qMax(kind == Nav ? 36 : kind == Segment || kind == Ghost ? 30 : 34, fontMetrics().height() + 12);
        if (text().isEmpty()) return {h, h};
        return {fontMetrics().horizontalAdvance(text()) + 28 + (glyph.isEmpty() ? 0 : 22), h};
    }
    QSize minimumSizeHint() const override { return sizeHint(); }

protected:
    void paintEvent(QPaintEvent *) override {
        const auto c = Colors::now();
        QPainter p(this);
        p.setRenderHint(QPainter::Antialiasing);
        const bool over = underMouse() && isEnabled();
        const QRectF r = QRectF(rect()).adjusted(0.5, 0.5, -0.5, -0.5);
        QColor back = Qt::transparent, edge = Qt::transparent, ink = c.text;
        if (kind == Primary || kind == Danger) {
            back = kind == Primary ? c.accent : QColor(0xbd3524);
            back = isDown() ? back.darker(125) : over ? back.lighter(110) : back;
            ink = Qt::white;
        } else {
            back = isDown() ? faint(c.text, 0.14) : over ? faint(c.text, 0.07) : back;
            if (kind == Plain) edge = mix(c.text, c.surface, 0.78);
            if (kind == Ghost || kind == Segment || kind == Nav) ink = isChecked() ? c.text : c.dim;
            if (isChecked()) back = kind == Nav ? faint(c.accent, 0.16) : faint(c.text, 0.09);
            if (over && glyph == "trash") ink = c.red;
        }
        if (!isEnabled()) p.setOpacity(0.45);
        p.setPen(edge);
        p.setBrush(back);
        p.drawRoundedRect(r, 7, 7);
        if (hasFocus() && keyboard) {
            p.setPen(QPen(c.link, 2));
            p.setBrush(Qt::NoBrush);
            p.drawRoundedRect(r.adjusted(1, 1, -1, -1), 6, 6);
        }
        const bool only = text().isEmpty();
        double x = only ? (width() - 18) / 2.0 : 12;
        if (!glyph.isEmpty()) {
            drawIcon(&p, glyph, QRectF(x, (height() - 18) / 2.0, 18, 18), kind == Nav && isChecked() ? c.link : ink);
            x += 24;
        }
        if (only) return;
        p.setPen(ink);
        p.setFont(kind == Nav && isChecked() ? scaled(font(), 1, QFont::DemiBold) : font());
        if (kind == Nav) {
            p.drawText(QRectF(x + 2, 0, width() - x, height()), Qt::AlignVCenter, text());
            p.setPen(c.dim);
            p.setFont(scaled(font(), 0.92));
            p.drawText(QRectF(0, 0, width() - 12, height()), Qt::AlignVCenter | Qt::AlignRight, note);
        } else {
            p.drawText(glyph.isEmpty() ? QRectF(rect()) : QRectF(x, 0, width() - x - 10, height()), glyph.isEmpty() ? Qt::AlignCenter : int(Qt::AlignVCenter), text());
        }
    }
    void focusInEvent(QFocusEvent *e) override {
        keyboard = e->reason() == Qt::TabFocusReason || e->reason() == Qt::BacktabFocusReason || e->reason() == Qt::ShortcutFocusReason;
        QPushButton::focusInEvent(e);
    }

private:
    Kind kind;
    QString glyph, note;
    bool keyboard = false;
};

// A checkbox that matches the ones in the lists.
class Tick : public QCheckBox {
public:
    explicit Tick(const QString &text) : QCheckBox(text) { setAttribute(Qt::WA_MacShowFocusRect, false); } // it underlines its text instead
    static void draw(QPainter *p, const Colors &c, const QRectF &box, bool on) {
        p->setRenderHint(QPainter::Antialiasing);
        p->setPen(on ? Qt::NoPen : QPen(mix(c.text, c.surface, 0.55), 1.4));
        p->setBrush(on ? QBrush(c.accent) : QBrush(Qt::NoBrush));
        p->drawRoundedRect(box, 5, 5);
        if (on) drawIcon(p, "check", box.adjusted(1, 1, -1, -1), Qt::white);
    }
    QSize sizeHint() const override { return {fontMetrics().horizontalAdvance(text()) + 32, 28}; }

protected:
    bool hitButton(const QPoint &at) const override { return rect().contains(at); }
    void paintEvent(QPaintEvent *) override {
        const auto c = Colors::now();
        QPainter p(this);
        draw(&p, c, QRectF(1, (height() - 18) / 2.0, 18, 18), isChecked());
        p.setPen(c.text);
        QFont f = font();
        f.setUnderline(hasFocus());
        p.setFont(f);
        p.drawText(rect().adjusted(28, 0, 0, 0), Qt::AlignVCenter, text());
    }
};

// ---- lists ----

// Sorts by a number where a column has one, otherwise by its text.
struct Row : QTreeWidgetItem {
    using QTreeWidgetItem::QTreeWidgetItem;
    bool operator<(const QTreeWidgetItem &other) const override {
        const int c = treeWidget() ? treeWidget()->sortColumn() : 0;
        const QVariant a = data(c, Qt::UserRole + 1), b = other.data(c, Qt::UserRole + 1);
        return a.isValid() || b.isValid() ? a.toDouble() < b.toDouble() : text(c).localeAwareCompare(other.text(c)) < 0;
    }
    void number(int column, const QString &text, double value) {
        setText(column, text);
        setData(column, Qt::UserRole + 1, value);
    }
    QString id() const { return data(0, Qt::UserRole).toString(); }
};

// Column headings, with the sort arrow next to the text on whichever side has room.
class Headings : public QHeaderView {
public:
    explicit Headings(QWidget *parent) : QHeaderView(Qt::Horizontal, parent) { setSectionsClickable(true); }
    QSize sizeHint() const override { return {QHeaderView::sizeHint().width(), fontMetrics().height() + 18}; }

protected:
    void paintSection(QPainter *p, const QRect &r, int column) const override {
        const auto c = Colors::now();
        const auto *m = model();
        const QString text = m->headerData(column, Qt::Horizontal).toString();
        const bool right = m->headerData(column, Qt::Horizontal, Qt::TextAlignmentRole).toInt() & Qt::AlignRight, sorted = sortIndicatorSection() == column && !text.isEmpty();
        const QRect in = r.adjusted(column ? 8 : 20, 0, column == count() - 1 ? -16 : -8, 0);
        p->save();
        p->fillRect(r, c.surface);
        p->fillRect(QRect(r.left(), r.bottom(), r.width(), 1), c.line);
        p->setPen(sorted ? c.text : c.dim);
        p->drawText(in, Qt::AlignVCenter | (right ? Qt::AlignRight : Qt::AlignLeft), text);
        if (sorted) {
            const int w = p->fontMetrics().horizontalAdvance(text);
            const QRectF box(right ? in.right() - w - 19 : in.left() + w + 3, in.center().y() - 7, 16, 16);
            if (sortIndicatorOrder() == Qt::DescendingOrder) drawIcon(p, "down", box, c.dim);
            else {
                p->translate(box.center());
                p->rotate(180);
                drawIcon(p, "down", QRectF(-8, -8, 16, 16), c.dim);
            }
        }
        p->restore();
    }
};

// A tree with roomy rows, and buttons and links inside them. Keyboard use and screen readers work as in any Qt tree.
class List : public QTreeWidget {
public:
    // What a cell shows besides its text.
    enum { Sub = Qt::UserRole + 2, Pill, Links, Spark, Buttons, Glyph, Share };
    std::function<void(Row *, const QString &)> hit; // a button or link in a row, by name

    explicit List(const QStringList &columns) {
        setHeader(new Headings(this));
        setHeaderLabels(columns);
        setSelectionMode(ExtendedSelection);
        setRootIsDecorated(false);
        setIndentation(0);
        setSortingEnabled(true);
        sortByColumn(0, Qt::AscendingOrder);
        setContextMenuPolicy(Qt::ActionsContextMenu);
        setFrameShape(NoFrame);
        setMouseTracking(true);
        setVerticalScrollMode(ScrollPerPixel);
        setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
        header()->setStretchLastSection(false);
        header()->setSectionsMovable(false);
        header()->setMinimumSectionSize(40);
        header()->setDefaultAlignment(Qt::AlignLeft | Qt::AlignVCenter);
        header()->setSectionResizeMode(0, QHeaderView::Stretch);
    }
    void widths(const QList<int> &w) {
        for (int i = 0; i < w.size(); i++) {
            header()->setSectionResizeMode(i + 1, QHeaderView::Fixed);
            header()->resizeSection(i + 1, w[i]);
        }
    }
    // Numbers line up on the right, and so does their heading.
    void numbers(std::initializer_list<int> columns) {
        for (int c : columns) headerItem()->setTextAlignment(c, Qt::AlignRight | Qt::AlignVCenter);
    }
    static void height(QTreeWidgetItem *i, int h) { i->setSizeHint(0, {10, h}); }

protected:
    struct Part {
        QRect area;
        QString name, label;
    };

    QRect cell(const QRect &row, int column, bool member) const {
        QRect r(header()->sectionViewportPosition(column), row.top(), header()->sectionSize(column), row.height());
        return r.adjusted(column ? 8 : member ? 44 : 20, 0, column == columnCount() - 1 ? -16 : -8, 0);
    }

    // Everything in a row that can be clicked by itself.
    QList<Part> parts(const QTreeWidgetItem *i, const QRect &row) const {
        QList<Part> out;
        if (i->childCount()) out << Part{QRect(row.left() + 10, row.top(), 30, row.height()), "fold", i->isExpanded() ? "Collapse" : "Expand"};
        for (int c = 0; c < columnCount(); c++) {
            if (isColumnHidden(c)) continue;
            const QRect r = cell(row, c, i->parent());
            const auto names = i->data(c, Buttons).toStringList();
            int x = r.right() + 1;
            for (qsizetype n = names.size() - 1; n >= 0; n--) {
                x -= 32;
                const auto name = names[n].section('|', 0, 0);
                out << Part{QRect(x, r.center().y() - 14, 30, 30), name, names[n].section('|', 1)};
            }
            x = r.left();
            for (const auto &link : i->data(c, Links).toStringList()) {
                const int w = fontMetrics().horizontalAdvance(link) + 16;
                if (x + w > r.right()) break;
                out << Part{QRect(x, r.center().y() - 11, w, 23), "link " + link, link.contains('/') ? QString() : link[0].isDigit() ? "Open http://localhost:" + link : link};
                x += w + 6;
            }
        }
        if (i->data(0, Qt::CheckStateRole).isValid()) out << Part{row, "check", {}};
        return out;
    }

    Part partAt(const QPoint &at) const {
        if (const auto *i = itemAt(at)) {
            for (const auto &p : parts(i, rowRect(i))) {
                if (p.area.contains(at)) return p;
            }
        }
        return {};
    }

    QRect rowRect(const QTreeWidgetItem *i) const {
        const QRect r = visualItemRect(i);
        return {0, r.top(), viewport()->width(), r.height()};
    }

    void drawRow(QPainter *p, const QStyleOptionViewItem &option, const QModelIndex &index) const override {
        const auto *i = itemFromIndex(index);
        const auto c = Colors::now();
        const QRect row(0, option.rect.top(), viewport()->width(), option.rect.height());
        const bool over = i == hovered, chosen = i->isSelected();
        p->save();
        p->setRenderHint(QPainter::Antialiasing);
        const QRectF plate = QRectF(row).adjusted(8, 1, -8, -1);
        p->setPen(Qt::NoPen);
        if (chosen || over) {
            p->setBrush(chosen ? faint(c.accent, over ? 0.18 : 0.14) : faint(c.text, 0.04));
            p->drawRoundedRect(plate, 8, 8);
        }
        if (hasFocus() && currentItem() == i && keyboard) {
            p->setPen(QPen(c.link, 1.5));
            p->setBrush(Qt::NoBrush);
            p->drawRoundedRect(plate.adjusted(1, 1, -1, -1), 7, 7);
        }
        for (int n = 0; n < columnCount(); n++) {
            if (!isColumnHidden(n)) drawCell(p, c, i, n, cell(row, n, i->parent()), i->childCount() > 0);
        }
        for (const auto &part : parts(i, row)) drawPart(p, c, i, part, over || chosen);
        p->restore();
    }

    void drawCell(QPainter *p, const Colors &c, const QTreeWidgetItem *i, int n, QRect r, bool group) const {
        const auto elided = [&](const QRect &in, int flags, const QString &t) { p->drawText(in, flags, p->fontMetrics().elidedText(t, n ? Qt::ElideRight : Qt::ElideMiddle, in.width())); };
        const QString text = i->text(n), sub = i->data(n, Sub).toString();
        const QFont minor = scaled(font(), 0.92);
        if (n == 0) {
            if (i->data(0, Qt::CheckStateRole).isValid()) {
                Tick::draw(p, c, QRectF(r.left(), r.center().y() - 8, 18, 18), i->checkState(0) == Qt::Checked);
                r.setLeft(r.left() + 32);
            }
            if (group) r.setLeft(r.left() + 24);
            if (const auto g = i->data(0, Glyph).toString(); !g.isEmpty()) {
                const QRectF box(r.left(), r.center().y() - 17, 36, 36);
                const auto tone = Tone(i->data(0, Pill).toInt());
                const QColor ink = c.of(tone);
                p->setPen(Qt::NoPen);
                p->setBrush(faint(ink, 0.13));
                p->drawRoundedRect(box, 9, 9);
                drawIcon(p, g, box.adjusted(8, 8, -8, -8), ink);
                r.setLeft(r.left() + 48);
            }
            p->setPen(c.text);
            p->setFont(scaled(font(), 1, QFont::DemiBold));
            if (sub.isEmpty()) return elided(r, Qt::AlignVCenter, text);
            if (group) {
                const int w = qMin(p->fontMetrics().horizontalAdvance(text), r.width());
                elided(r, Qt::AlignVCenter, text);
                p->setPen(c.dim);
                p->setFont(minor);
                return elided(r.adjusted(w + 10, 0, 0, 0), Qt::AlignVCenter, sub);
            }
            const int mid = r.center().y();
            elided(QRect(r.left(), r.top(), r.width(), mid - r.top() + 1), Qt::AlignBottom, text);
            p->setPen(c.dim);
            p->setFont(minor);
            return elided(QRect(r.left(), mid + 3, r.width(), r.bottom() - mid - 3), Qt::AlignTop, sub);
        }
        if (i->data(n, Pill).isValid()) {
            const QColor ink = c.of(Tone(i->data(n, Pill).toInt()));
            p->setFont(scaled(font(), 0.92, QFont::DemiBold));
            const int w = qMin(p->fontMetrics().horizontalAdvance(text) + 28, r.width());
            const QRect box(r.left(), sub.isEmpty() ? r.center().y() - 10 : r.center().y() - 21, w, 22);
            p->setPen(Qt::NoPen);
            p->setBrush(faint(ink, 0.13));
            p->drawRoundedRect(box, 11, 11);
            p->setBrush(ink);
            p->drawEllipse(QPointF(box.left() + 12, box.center().y() + 0.5), 3, 3);
            p->setPen(ink);
            elided(box.adjusted(20, 0, -4, 0), Qt::AlignVCenter, text);
            if (sub.isEmpty()) return;
            p->setPen(c.dim);
            p->setFont(minor);
            return elided(QRect(r.left() + 2, box.bottom() + 4, r.width(), 18), Qt::AlignTop, sub);
        }
        const auto points = i->data(n, Spark).toList();
        if (points.size() > 1) {
            const QRectF box(r.left(), r.center().y() - 11, 60, 22);
            double top = 5; // so that an idle container draws a flat line and not noise
            for (const auto &v : points) top = qMax(top, v.toDouble());
            QPolygonF line;
            for (qsizetype k = 0; k < points.size(); k++) line << QPointF(box.right() - (points.size() - 1 - k) * box.width() / 29, box.bottom() - points[k].toDouble() / top * box.height());
            QPolygonF area = line;
            area << QPointF(line.last().x(), box.bottom()) << QPointF(line.first().x(), box.bottom());
            p->setPen(Qt::NoPen);
            p->setBrush(faint(c.link, 0.15));
            p->drawPolygon(area);
            p->setPen(QPen(c.link, 1.5, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
            p->drawPolyline(line);
        }
        if (i->data(n, Links).isValid()) return; // drawn as parts
        p->setFont(font());
        p->setPen(i->data(n, Qt::UserRole + 1).isValid() ? c.text : c.dim);
        const auto share = i->data(n, Share);
        const bool right = i->textAlignment(n) & Qt::AlignRight;
        elided(share.isValid() ? r.adjusted(0, 0, 0, -10) : r, Qt::AlignVCenter | (right ? Qt::AlignRight : Qt::AlignLeft), text);
        if (share.isValid()) {
            const QRectF track(r.left(), r.center().y() + 9, r.width(), 4);
            p->setPen(Qt::NoPen);
            p->setBrush(faint(c.text, 0.08));
            p->drawRoundedRect(track, 2, 2);
            p->setBrush(c.link);
            p->drawRoundedRect(QRectF(track.left(), track.top(), qMax(4.0, track.width() * share.toDouble()), 4), 2, 2);
        }
    }

    void drawPart(QPainter *p, const Colors &c, const QTreeWidgetItem *i, const Part &part, bool active) const {
        const bool over = i == hovered && part.name == hoveredPart, down = over && part.name == pressed;
        if (part.name == "check") return;
        if (part.name == "fold") return drawIcon(p, i->isExpanded() ? "down" : "right", QRectF(part.area.left() + 4, part.area.center().y() - 9, 20, 20), over ? c.text : c.dim);
        p->setPen(Qt::NoPen);
        if (part.name.startsWith("link ")) {
            const bool web = !part.label.isEmpty();
            p->setBrush(faint(web ? c.link : c.dim, down ? 0.3 : over && web ? 0.22 : 0.12));
            p->drawRoundedRect(part.area, 6, 6);
            p->setPen(web ? c.link : c.dim);
            p->setFont(font());
            return p->drawText(part.area, Qt::AlignCenter, part.name.mid(5));
        }
        if (!active) return; // buttons show up where the pointer or the selection is
        if (over) {
            p->setBrush(faint(c.text, down ? 0.18 : 0.1));
            p->drawRoundedRect(part.area, 7, 7);
        }
        drawIcon(p, part.name, QRectF(part.area).adjusted(6, 6, -6, -6), over ? (part.name == "trash" ? c.red : c.text) : c.dim);
    }

    void point(const QPoint &at) {
        auto *i = itemAt(at);
        const auto part = i ? partAt(at) : Part();
        if (i == hovered && part.name == hoveredPart) return;
        hovered = i;
        hoveredPart = part.name;
        viewport()->setCursor(part.name.isEmpty() || (part.label.isEmpty() && part.name != "check") ? Qt::ArrowCursor : Qt::PointingHandCursor);
        viewport()->update();
    }
    void mouseMoveEvent(QMouseEvent *e) override {
        point(e->pos());
        if (pressed.isEmpty()) QTreeWidget::mouseMoveEvent(e);
    }
    void mousePressEvent(QMouseEvent *e) override {
        keyboard = false;
        point(e->pos());
        if (e->button() == Qt::LeftButton && !hoveredPart.isEmpty()) {
            pressed = hoveredPart;
            return viewport()->update();
        }
        QTreeWidget::mousePressEvent(e);
        if (!itemAt(e->pos())) clearSelection();
    }
    void mouseReleaseEvent(QMouseEvent *e) override {
        if (pressed.isEmpty()) return QTreeWidget::mouseReleaseEvent(e);
        point(e->pos());
        const QString was = std::exchange(pressed, {});
        viewport()->update();
        auto *i = static_cast<Row *>(itemAt(e->pos()));
        if (!i || was != hoveredPart) return;
        if (was == "fold") i->setExpanded(!i->isExpanded());
        else if (was == "check") i->setCheckState(0, i->checkState(0) == Qt::Checked ? Qt::Unchecked : Qt::Checked);
        else if (hit) hit(i, was);
    }
    void mouseDoubleClickEvent(QMouseEvent *e) override {
        if (partAt(e->pos()).name.isEmpty()) QTreeWidget::mouseDoubleClickEvent(e);
        else mousePressEvent(e); // a fast second click on a button is still a click
    }
    void keyPressEvent(QKeyEvent *e) override {
        keyboard = true;
        viewport()->update();
        QTreeWidget::keyPressEvent(e);
    }
    bool viewportEvent(QEvent *e) override {
        if (e->type() == QEvent::ToolTip) {
            const auto *help = static_cast<QHelpEvent *>(e);
            const auto part = partAt(help->pos());
            if (part.label.isEmpty()) QToolTip::hideText();
            else QToolTip::showText(help->globalPos(), part.label.toHtmlEscaped(), viewport(), part.area);
            return true;
        }
        if (e->type() == QEvent::Leave) {
            hovered = nullptr;
            hoveredPart.clear();
            viewport()->update();
        }
        return QTreeWidget::viewportEvent(e);
    }
    // The remembered row may be the one that goes away.
    void rowsAboutToBeRemoved(const QModelIndex &parent, int from, int to) override {
        hovered = nullptr;
        QTreeWidget::rowsAboutToBeRemoved(parent, from, to);
    }

private:
    const QTreeWidgetItem *hovered = nullptr; // only compared, never followed
    QString hoveredPart, pressed;
    bool keyboard = false;
};

// ---- messages ----

// A note at the bottom that slides in. Errors stay until clicked, or until the next message.
class Toast : public QWidget {
public:
    explicit Toast(QWidget *parent) : QWidget(parent) {
        hide();
        setCursor(Qt::PointingHandCursor);
        away.setSingleShot(true);
        connect(&away, &QTimer::timeout, this, [this] { slide(0); });
        slider.setEasingCurve(QEasingCurve::OutQuart);
        connect(&slider, &QVariantAnimation::valueChanged, this, [this](const QVariant &v) {
            shown = v.toDouble();
            place();
        });
        connect(&slider, &QVariantAnimation::finished, this, [this] { if (shown <= 0) hide(); });
    }
    void say(const QString &message, Tone t, int ms) {
        text = message;
        tone = t;
        away.stop();
        if (ms) away.start(ms);
        place();
        show();
        raise();
        slide(1);
        update();
        QAccessibleAnnouncementEvent event(this, message);
        QAccessible::updateAccessibility(&event);
    }
    void place() {
        const int width = qMin(parentWidget()->width() - 48, 560);
        const QRect t = QFontMetrics(font()).boundingRect(QRect(0, 0, width - 76, 2000), Qt::TextWordWrap, text);
        const QSize s(qMin(width, t.width() + 78), qMin(t.height() + 26, parentWidget()->height() - 48));
        setGeometry((parentWidget()->width() - s.width()) / 2, parentWidget()->height() - s.height() - 24 + qRound((1 - shown) * 16), s.width(), s.height());
        update();
    }
    QString text;

protected:
    void paintEvent(QPaintEvent *) override {
        const auto c = Colors::now();
        const bool dark = c.surface.lightness() < 128;
        QPainter p(this);
        p.setRenderHint(QPainter::Antialiasing);
        p.setOpacity(shown);
        p.setPen(faint(Qt::white, dark ? 0.16 : 0));
        p.setBrush(dark ? QColor(0x3a3f44) : QColor(0x24292e));
        p.drawRoundedRect(QRectF(rect()).adjusted(0.5, 0.5, -0.5, -0.5), 10, 10);
        const QColor ink = tone == Tone::Bad ? QColor(0xf58f80) : tone == Tone::Good ? QColor(0x5fce9a) : QColor(0x9cc9ea);
        drawIcon(&p, tone == Tone::Bad ? "warning" : tone == Tone::Good ? "check" : "restart", QRectF(14, 12, 20, 20), ink);
        p.setPen(Qt::white);
        p.drawText(QRect(44, 13, width() - 76, height() - 20), Qt::TextWordWrap, text);
        drawIcon(&p, "close", QRectF(width() - 28, 14, 16, 16), faint(Qt::white, 0.6));
    }
    void mousePressEvent(QMouseEvent *) override { slide(0); }

private:
    void slide(double to) {
        slider.stop();
        slider.setStartValue(shown);
        slider.setEndValue(to);
        slider.setDuration(motion(to > 0 ? 220 : 140));
        slider.start();
    }
    QTimer away;
    QVariantAnimation slider;
    double shown = 0;
    Tone tone = Tone::Plain;
};

// ---- small pieces ----

inline QLabel *label(const QString &text, double size = 1, int weight = QFont::Normal, bool dim = false) {
    auto *l = new QLabel(text);
    l->setTextFormat(Qt::PlainText);
    l->setFont(scaled(l->font(), size, weight));
    if (dim) l->setForegroundRole(QPalette::PlaceholderText);
    return l;
}

// What a page says when it has nothing to list.
class Empty : public QWidget {
public:
    QLabel *title = label({}, 1.35, QFont::DemiBold), *text = label({}, 1, QFont::Normal, true), *code = label({});
    Button *button = nullptr;
    Empty(const QString &glyph, const QString &t, const QString &about, Button *b = nullptr) : button(b), glyph(glyph) {
        auto *l = new QVBoxLayout(this);
        l->setSpacing(8);
        l->addStretch(3);
        l->addSpacing(84); // the icon
        for (auto *x : {title, text, code}) {
            x->setAlignment(Qt::AlignCenter);
            x->setWordWrap(x == text);
            l->addWidget(x, 0, x == text ? Qt::Alignment() : Qt::AlignHCenter);
        }
        code->setFont(QFontDatabase::systemFont(QFontDatabase::FixedFont));
        code->setTextInteractionFlags(Qt::TextSelectableByMouse);
        code->hide();
        title->setText(t);
        text->setText(about);
        l->addSpacing(8);
        if (b) l->addWidget(b, 0, Qt::AlignHCenter);
        l->addStretch(4);
        round.setStartValue(0.0);
        round.setEndValue(1.0);
        round.setDuration(1400);
        round.setLoopCount(-1);
        connect(&round, &QVariantAnimation::valueChanged, this, [this] { update(box().adjusted(-4, -4, 4, 4).toAlignedRect()); });
    }

    // Something is on its way: a line runs around the icon until it is there. It only costs something while it can be seen.
    void wait(bool on) {
        waiting = on;
        if (on && isVisible()) round.start();
        else round.stop();
        update();
    }
    bool moves() const { return round.state() == QAbstractAnimation::Running; }

protected:
    void showEvent(QShowEvent *) override {
        if (waiting) round.start();
    }
    void hideEvent(QHideEvent *) override { round.stop(); }

    void paintEvent(QPaintEvent *) override {
        const auto c = Colors::now();
        QPainter p(this);
        p.setRenderHint(QPainter::Antialiasing);
        const QRectF box = this->box();
        p.setPen(Qt::NoPen);
        p.setBrush(faint(c.link, 0.12));
        p.drawRoundedRect(box, 18, 18);
        drawIcon(&p, glyph, box.adjusted(17, 17, -17, -17), c.link);
        if (!waiting) return;
        QPainterPath edge;
        edge.addRoundedRect(box, 18, 18);
        QPen line(c.link, 2.5, Qt::SolidLine, Qt::RoundCap);
        const double all = edge.length() / line.widthF(); // dashes are counted in widths of the line
        line.setDashPattern({all * 0.28, all * 0.72});
        line.setDashOffset(-all * round.currentValue().toDouble());
        p.setBrush(Qt::NoBrush);
        p.strokePath(edge, line);
    }

private:
    QRectF box() const { return {width() / 2.0 - 34, title->y() - 88.0, 68, 68}; }

    QString glyph;
    bool waiting = false;
    QVariantAnimation round;
};

// One bar made of coloured shares, with what they mean below it.
class ShareBar : public QWidget {
public:
    struct Part {
        QString name;
        double value;
    };
    ShareBar() { setFixedHeight(48); }
    void set(const QList<Part> &p) {
        parts = p;
        update();
    }

protected:
    void paintEvent(QPaintEvent *) override {
        const auto c = Colors::now();
        const QList<QColor> inks{c.link, c.green, c.amber, c.dim};
        double total = 0;
        for (const auto &x : parts) total += x.value;
        QPainter p(this);
        p.setRenderHint(QPainter::Antialiasing);
        p.setPen(Qt::NoPen);
        QPainterPath track;
        track.addRoundedRect(QRectF(0, 0, width(), 12), 6, 6);
        p.fillPath(track, faint(c.text, 0.08));
        double x = 0, key = 0;
        for (qsizetype i = 0; i < parts.size(); i++) {
            const QColor ink = inks[i % inks.size()];
            const double w = total > 0 ? parts[i].value / total * width() : 0;
            QPainterPath piece;
            piece.addRect(QRectF(x, 0, w - (i + 1 < parts.size() ? 2 : 0), 12));
            p.fillPath(track.intersected(piece), ink);
            x += w;
            p.setBrush(ink);
            p.drawEllipse(QPointF(key + 5, 33), 4, 4);
            const QString text = parts[i].name + "  " + sizeText(parts[i].value);
            p.setPen(c.dim);
            p.drawText(QRectF(key + 15, 22, width(), 22), Qt::AlignVCenter, text);
            p.setPen(Qt::NoPen);
            key += fontMetrics().horizontalAdvance(text) + 36;
        }
    }

private:
    QList<Part> parts;
};

// A thin bar for a duration.
class Meter : public QWidget {
public:
    Meter(double share, Tone tone) : share(share), tone(tone) { setFixedHeight(8); }

protected:
    void paintEvent(QPaintEvent *) override {
        const auto c = Colors::now();
        QPainter p(this);
        p.setRenderHint(QPainter::Antialiasing);
        p.setPen(Qt::NoPen);
        p.setBrush(faint(c.text, 0.07));
        p.drawRoundedRect(rect(), 4, 4);
        p.setBrush(c.of(tone));
        p.drawRoundedRect(QRectF(0, 0, qMax(8.0, width() * share), 8), 4, 4);
    }

private:
    double share;
    Tone tone;
};

// Dims timestamps, colours lines that report trouble, and marks what is being searched for.
class LogColors : public QSyntaxHighlighter {
public:
    using QSyntaxHighlighter::QSyntaxHighlighter;
    void find(const QString &text) {
        wanted = text;
        rehighlight();
    }
    int names = 0; // how much of every line is the container's name, which has a colour of its own

protected:
    void highlightBlock(const QString &line) override {
        static const QRegularExpression time(R"(^\[?\d{4}[-/]\d\d[-/]\d\d[T ]\d\d:\d\d:\d\d\S*)"), bad(R"(\b(error|fatal|panic|exception|critical|emerg)\b)", QRegularExpression::CaseInsensitiveOption), warn(R"(\b(warn|warning)\b)", QRegularExpression::CaseInsensitiveOption);
        const auto c = Colors::now();
        const QString said = line.mid(names);
        if (said.contains(bad)) setFormat(names, said.size(), c.red);
        else if (said.contains(warn)) setFormat(names, said.size(), c.amber);
        setFormat(names, time.match(said).capturedLength(), c.dim);
        if (wanted.isEmpty()) return;
        QTextCharFormat mark;
        mark.setBackground(QColor(0xffd75e));
        mark.setForeground(Qt::black);
        for (qsizetype i = 0; (i = line.indexOf(wanted, i, Qt::CaseInsensitive)) >= 0; i += wanted.size()) setFormat(i, wanted.size(), mark);
    }

private:
    QString wanted;
};

// As tall as what is in it, until that would not fit on the screen; then it scrolls.
class Fitted : public QScrollArea {
public:
    explicit Fitted(QWidget *w) {
        setFrameShape(QFrame::NoFrame);
        setWidgetResizable(true);
        setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
        setWidget(w);
        w->setAutoFillBackground(false);
        viewport()->setAutoFillBackground(false);
    }
    QSize sizeHint() const override {
        const QSize s = widget()->sizeHint();
        const int most = screen()->availableSize().height() * 2 / 3;
        return {s.width() + (s.height() > most ? verticalScrollBar()->sizeHint().width() : 0), qMin(s.height(), most)};
    }
    QSize minimumSizeHint() const override { return sizeHint(); }

protected:
    bool eventFilter(QObject *o, QEvent *e) override {
        if (o == widget() && e->type() == QEvent::LayoutRequest) updateGeometry();
        return QScrollArea::eventFilter(o, e);
    }
};

// Rows of two fields that belong together, such as a port here and a port in the container.
class Pairs : public QWidget {
public:
    std::function<void()> changed; // what is in the rows
    Pairs(const QString &left, const QString &right, const QString &add, bool folders = false) : left(left), right(right), folders(folders) {
        auto *l = new QVBoxLayout(this);
        l->setContentsMargins(0, 0, 0, 0);
        l->setSpacing(6);
        l->addLayout(rows = new QVBoxLayout);
        rows->setSpacing(6);
        auto *b = new Button(Button::Ghost, "plus", add);
        connect(b, &QPushButton::clicked, this, [this] { this->add()->setFocus(); });
        l->addWidget(b, 0, Qt::AlignLeft);
    }
    QLineEdit *add(const QString &a = {}, const QString &b = {}) {
        auto *row = new QWidget;
        auto *l = new QHBoxLayout(row);
        l->setContentsMargins(0, 0, 0, 0);
        auto *from = new QLineEdit(a), *to = new QLineEdit(b);
        from->setPlaceholderText(left);
        to->setPlaceholderText(right);
        from->setAccessibleName(left);
        to->setAccessibleName(right);
        l->addWidget(from, 1);
        if (folders) {
            auto *pick = new Button(Button::Ghost, "folder", {}, "Choose a folder");
            connect(pick, &QPushButton::clicked, this, [=, this] {
                if (const auto dir = QFileDialog::getExistingDirectory(this, "Choose a folder"); !dir.isEmpty()) from->setText(QDir::toNativeSeparators(dir));
            });
            l->addWidget(pick);
        }
        l->addWidget(label("→", 1, QFont::Normal, true));
        l->addWidget(to, 1);
        auto *drop = new Button(Button::Ghost, "close", {}, "Remove");
        connect(drop, &QPushButton::clicked, row, [=, this] {
            rows->removeWidget(row);
            row->hide();
            row->deleteLater();
            if (changed) changed();
        });
        l->addWidget(drop);
        rows->addWidget(row);
        for (auto *f : {from, to}) connect(f, &QLineEdit::textChanged, this, [this] { if (changed) changed(); });
        if (changed) changed();
        return from;
    }
    // Rows where at least one side is filled in.
    QList<std::pair<QString, QString>> values() const {
        QList<std::pair<QString, QString>> out;
        for (int i = 0; i < rows->count(); i++) {
            const auto f = rows->itemAt(i)->widget()->findChildren<QLineEdit *>();
            if (!f[0]->text().trimmed().isEmpty() || !f[1]->text().trimmed().isEmpty()) out << std::pair(f[0]->text().trimmed(), f[1]->text().trimmed());
        }
        return out;
    }

private:
    QString left, right;
    bool folders;
    QVBoxLayout *rows;
};
