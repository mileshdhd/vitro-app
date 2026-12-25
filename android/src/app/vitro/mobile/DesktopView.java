package app.vitro.mobile;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.RectF;
import android.view.HapticFeedbackConstants;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewConfiguration;

/** No global gestures: input outside the letterboxed frame never clicks Windows. */
final class DesktopView extends View {
    private final Viewport view = new Viewport();
    private final RectF dest = new RectF();
    private final Paint paint = new Paint(Paint.FILTER_BITMAP_FLAG);
    private Bitmap bitmap;
    private final int slop;
    private final float density;
    private float startX, startY, lastX, lastY, span, scroll;
    private boolean tap, multi, scaling, holding, drag, stopped;
    private final Runnable rightClick = () -> {
        if (!tap || multi || stopped) return;
        tap = false;
        click(startX, startY, 1);
        performHapticFeedback(HapticFeedbackConstants.LONG_PRESS);
    };

    DesktopView(Context context) {
        super(context);
        slop = ViewConfiguration.get(context).getScaledTouchSlop();
        density = getResources().getDisplayMetrics().density;
        paint.setTextAlign(Paint.Align.CENTER);
        paint.setTextSize(15 * density);
        paint.setColor(0xffbdc8e0);
        setContentDescription("Экран компьютера");
        setBackgroundColor(0xff090c13);
    }

    boolean update(int[] pixels) {
        if (stopped || pixels.length < 3) return false;
        int w = pixels[0], h = pixels[1];
        if (w <= 0 || h <= 0 || (long) w * h != pixels.length - 2 || pixels.length > 2300002) return false;
        if (bitmap == null || bitmap.getWidth() != w || bitmap.getHeight() != h) {
            release();
            bitmap = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
            view.resize(getWidth(), getHeight(), w, h);
        }
        bitmap.setPixels(pixels, 2, w, 0, 0, w, h);
        invalidate();
        return true;
    }

    @Override protected void onSizeChanged(int w, int h, int oldW, int oldH) {
        release();
        view.resize(w, h, view.frameWidth, view.frameHeight);
    }

    @Override protected void onDraw(Canvas canvas) {
        if (bitmap == null) {
            canvas.drawText("Получаем изображение…", getWidth() / 2f, getHeight() / 2f, paint);
            return;
        }
        dest.set(view.left, view.top, view.left + view.width, view.top + view.height);
        canvas.drawBitmap(bitmap, null, dest, paint);
    }

    void fit() {
        release();
        view.fit();
        invalidate();
    }

    boolean toggleDrag() {
        release();
        drag = !drag;
        return drag;
    }

    private void move(float x, float y) {
        Bridge.event(0, view.x(x), view.y(y));
    }

    private void click(float x, float y, int button) {
        move(x, y);
        Bridge.event(1, button, 1);
        Bridge.event(1, button, 0);
    }

    private void release() {
        removeCallbacks(rightClick);
        if (holding) Bridge.event(1, 0, 0);
        holding = tap = multi = scaling = false;
    }

    void stop() {
        stopped = true;
        release();
        bitmap = null;
    }

    @Override public boolean performClick() {
        super.performClick();
        return true;
    }

    @Override public boolean onTouchEvent(MotionEvent e) {
        if (bitmap == null || stopped) return false;
        float x = e.getX(), y = e.getY();
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                release();
                if (!view.inside(x, y)) return false;
                startX = lastX = x;
                startY = lastY = y;
                if (drag) {
                    move(x, y);
                    Bridge.event(1, 0, 1);
                    holding = true;
                } else {
                    tap = true;
                    postDelayed(rightClick, ViewConfiguration.getLongPressTimeout());
                }
                return true;
            case MotionEvent.ACTION_POINTER_DOWN:
                release();
                multi = true;
                span = (float) Math.hypot(e.getX(1) - x, e.getY(1) - y);
                lastY = (e.getY(1) + y) / 2;
                scroll = 0;
                move(x, y);
                return true;
            case MotionEvent.ACTION_MOVE:
                if (multi) {
                    if (e.getPointerCount() != 2) return true;
                    float midX = (e.getX(1) + x) / 2, midY = (e.getY(1) + y) / 2;
                    float distance = (float) Math.hypot(e.getX(1) - x, e.getY(1) - y);
                    if (Math.abs(distance - span) > slop * 2) scaling = true;
                    if (scaling) {
                        if (span > 0) view.pinch(midX, midY, distance / span);
                        span = distance;
                        invalidate();
                    } else {
                        scroll += (midY - lastY) / density;
                        int ticks = (int) (scroll / 26);
                        if (ticks != 0) {
                            Bridge.event(2, 0, 120 * ticks);
                            scroll -= ticks * 26;
                        }
                    }
                    lastY = midY;
                    return true;
                }
                if (Math.hypot(x - startX, y - startY) > slop) {
                    tap = false;
                    removeCallbacks(rightClick);
                }
                if (holding || (!tap && view.zoom <= 1)) move(x, y);
                else if (!tap) {
                    view.pan(x - lastX, y - lastY);
                    invalidate();
                }
                lastX = x;
                lastY = y;
                return true;
            case MotionEvent.ACTION_UP:
                if (holding) move(x, y);
                if (tap && view.inside(x, y) && Math.hypot(x - startX, y - startY) <= slop) {
                    click(x, y, 0);
                    performClick();
                }
                release();
                return true;
            case MotionEvent.ACTION_CANCEL:
                release();
                return true;
            default:
                return true;
        }
    }
}
