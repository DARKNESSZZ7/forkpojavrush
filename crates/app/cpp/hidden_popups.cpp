#include "hidden_popups.h"

#include <QtCore/QEvent>
#include <QtCore/QList>
#include <QtCore/QPointer>
#include <QtGui/QGuiApplication>
#include <QtQuick/QQuickWindow>
// The private headers below: checked with Qt 6.12.0.
#include <QtQuick/private/qquickanimation_p.h>
#include <QtQuick/private/qquickanimator_p.h>
#include <QtQuick/private/qquicktransition_p.h>
#include <QtQuickTemplates2/private/qquickoverlay_p.h>
#include <QtQuickTemplates2/private/qquickpopup_p_p.h>

#include <algorithm>

namespace {

// A popup comes and leaves with animators, which run on the render thread of its window. A hidden
// window has none: a popup that leaves stays there for good, and the animation that never ends makes
// every window that shows draw a frame at each refresh of the display.
class EndHiddenPopups : public QObject
{
public:
    using QObject::QObject;

protected:
    bool eventFilter(QObject *receiver, QEvent *event) override
    {
        if (event->type() != QEvent::Hide && event->type() != QEvent::DynamicPropertyChange)
            return false;
        auto *window = qobject_cast<QQuickWindow *>(receiver);
        if (!window)
            return false;
        if (event->type() == QEvent::DynamicPropertyChange) {
            // Qt gives a window its overlay, where its popups show, with the first one.
            if (static_cast<QDynamicPropertyChangeEvent *>(event)->propertyName() == "_q_QQuickOverlay")
                watch(QQuickOverlay::overlay(window));
            return false;
        }
        // What hears that a popup closed can delete it, and others.
        QList<QPointer<QQuickPopup>> popups;
        for (QObject *child : window->children())
            add(child, popups);
        collect(window->contentItem(), popups);
        for (const QPointer<QQuickPopup> &popup : std::as_const(popups))
            rest(popup);
        return false;
    }

private:
    // A popup comes into the overlay just before its enter starts.
    void watch(QQuickOverlay *overlay)
    {
        if (!overlay)
            return;
        connect(overlay, &QQuickItem::childrenChanged, this, [this, overlay] {
            if (overlay->window() && !overlay->window()->isVisible())
                QMetaObject::invokeMethod(overlay, [this, overlay] { opened(overlay); }, Qt::QueuedConnection);
        });
    }

    void opened(QQuickOverlay *overlay)
    {
        if (!overlay->window() || overlay->window()->isVisible())
            return;
        QList<QPointer<QQuickPopup>> popups;
        for (QQuickItem *child : overlay->childItems())
            add(child->parent(), popups);
        for (const QPointer<QQuickPopup> &popup : std::as_const(popups))
            rest(popup);
    }

    // The popups at work in `item` and below it. One that shows has its own item in the window. One
    // that closed while it came in is out of the window at once, but its exit goes on: it is found
    // at the item that it belongs to.
    static void collect(QQuickItem *item, QList<QPointer<QQuickPopup>> &popups)
    {
        add(item->parent(), popups);
        for (QObject *child : item->children())
            add(child, popups);
        for (QQuickItem *child : item->childItems())
            collect(child, popups);
    }

    static void add(QObject *object, QList<QPointer<QQuickPopup>> &popups)
    {
        auto *popup = qobject_cast<QQuickPopup *>(object);
        if (popup && (popup->isVisible() || QQuickPopupPrivate::get(popup)->transitionManager.isRunning())
            && !popups.contains(popup))
            popups.append(popup);
    }

    void rest(const QPointer<QQuickPopup> &popup)
    {
        if (popup)
            end(popup);
        // One that is still open: it can close while the window is hidden. The signal comes just
        // before the transition starts.
        if (!popup || !popup->isVisible())
            return;
        disconnect(popup, &QQuickPopup::aboutToHide, this, nullptr);
        connect(popup, &QQuickPopup::aboutToHide, this, [popup = popup.data()] {
            QMetaObject::invokeMethod(popup, [popup] { end(popup); }, Qt::QueuedConnection);
        }, Qt::SingleShotConnection);
    }

    static void end(QQuickPopup *popup)
    {
        auto *d = QQuickPopupPrivate::get(popup);
        if (!d->transitionManager.isRunning() || !d->window || d->window->isVisible())
            return;
        const QPointer<QQuickPopup> alive(popup);
        if (d->transitionState == QQuickPopupPrivate::EnterTransition) {
            // An animator that stops leaves its item where it was, here at its start: the popup would
            // not show when its window comes back.
            QList<Move> moves;
            if (popup->enter())
                collect(popup->enter()->animations(), moves);
            // With no animator the enter ends by itself.
            if (std::none_of(moves.cbegin(), moves.cend(), [](const Move &move) { return move.animator; }))
                return;
            d->transitionManager.cancel();
            if (alive && d->transitionState == QQuickPopupPrivate::EnterTransition)
                d->finalizeEnterTransition();
            for (const Move &move : std::as_const(moves)) {
                if (move.target)
                    move.target->setProperty(move.property.constData(), move.to);
            }
            return;
        }
        // A popup that closes before its enter is done is closed at once, and Qt then starts its exit
        // with no state. This closes the popup when its transition has an animator, and what hears
        // `closed` can open it again.
        d->transitionManager.cancel();
        if (alive && d->transitionState == QQuickPopupPrivate::ExitTransition)
            d->finalizeExitTransition();
    }

    // What an animation of the enter moves, and where to.
    struct Move
    {
        QPointer<QObject> target;
        QByteArray property;
        QVariant to;
        bool animator;
    };

    // Opens up the name of the property that an animator is for.
    struct Animator : QQuickAnimator
    {
        static constexpr auto name = &Animator::propertyName;
    };

    static void collect(QQmlListProperty<QQuickAbstractAnimation> animations, QList<Move> &moves)
    {
        for (qsizetype i = 0; i < animations.count(&animations); ++i) {
            QQuickAbstractAnimation *animation = animations.at(&animations, i);
            if (auto *group = qobject_cast<QQuickAnimationGroup *>(animation))
                collect(group->animations(), moves);
            else if (auto *animator = qobject_cast<QQuickAnimator *>(animation); animator && animator->targetItem())
                moves.append({ animator->targetItem(), (animator->*Animator::name)().toLatin1(), animator->to(), true });
            else if (auto *normal = qobject_cast<QQuickPropertyAnimation *>(animation); normal && normal->target() && !normal->property().isEmpty())
                moves.append({ normal->target(), normal->property().toLatin1(), normal->to(), false });
        }
    }
};

} // namespace

void hyperbox_app_end_hidden_popups()
{
    qApp->installEventFilter(new EndHiddenPopups(qApp));
}
