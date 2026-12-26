package io.github.rippelz.rustudio;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.PixelFormat;
import android.net.Uri;
import android.net.http.SslError;
import android.os.Build;
import android.os.Message;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;
import android.view.WindowManager.LayoutParams;
import android.view.inputmethod.InputMethodManager;
import android.webkit.CookieManager;
import android.webkit.JsResult;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.SslErrorHandler;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** Separate application panel so NativeActivity's input queue can't swallow WebView taps. */
final class BrowserPanel {
    private final Activity activity;
    private FrameLayout container;
    private WebView page;
    private WebView popup;
    private LayoutParams layout;
    private boolean addedToWindow;
    private boolean visible;
    private String lastUrl;
    private String pendingFrame;
    private boolean mainFrameFailed;
    volatile String status = "";

    BrowserPanel(Activity activity) {
        this.activity = activity;
    }

    private static boolean allowed(Uri uri) {
        if (uri == null) return false;
        String host = uri.getHost();
        return "https".equalsIgnoreCase(uri.getScheme()) && host != null && !host.isEmpty();
    }

    private static boolean allowedSubframe(Uri uri) {
        if (uri == null) return false;
        String scheme = uri.getScheme();
        if (scheme == null) return false;
        if ("https".equalsIgnoreCase(scheme)) {
            String host = uri.getHost();
            return host != null && !host.isEmpty();
        }
        return "about".equalsIgnoreCase(scheme)
                || "blob".equalsIgnoreCase(scheme)
                || "data".equalsIgnoreCase(scheme);
    }

    private static void configureSettings(WebView webView) {
        WebSettings settings = webView.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        settings.setSupportMultipleWindows(true);
        settings.setJavaScriptCanOpenWindowsAutomatically(true);
        // Strip Android's "; wv" token so Google Sign-In / SSO doesn't block with
        // 403 disallowed_useragent.
        String ua = settings.getUserAgentString();
        if (ua != null) {
            String cleaned = ua.replace("; wv)", ")").replace("; wv", "");
            if (!cleaned.equals(ua)) {
                settings.setUserAgentString(cleaned);
            }
        }
        CookieManager cookies = CookieManager.getInstance();
        cookies.setAcceptCookie(true);
        cookies.setAcceptThirdPartyCookies(webView, true);
    }

    private void closePopup() {
        if (popup != null) {
            if (container != null) {
                container.removeView(popup);
            }
            popup.stopLoading();
            popup.destroy();
            popup = null;
        }
    }

    private void attachInputListeners(WebView view) {
        view.setOnTouchListener((v, event) -> {
            if (event.getActionMasked() == MotionEvent.ACTION_DOWN) {
                focus(true, view);
            } else if (event.getActionMasked() == MotionEvent.ACTION_OUTSIDE) {
                focus(false, view);
            }
            return false;
        });
        view.setOnKeyListener((v, keyCode, event) -> {
            if (keyCode == KeyEvent.KEYCODE_BACK) {
                if (event.getAction() == KeyEvent.ACTION_UP) {
                    if (popup != null) {
                        if (popup.canGoBack()) popup.goBack();
                        else closePopup();
                    } else if (page != null && page.canGoBack()) {
                        page.goBack();
                    } else {
                        focus(false, page);
                    }
                }
                return true;
            }
            return false;
        });
    }

    private void createPage() {
        container = new FrameLayout(activity);
        page = new WebView(activity);
        configureSettings(page);
        page.setWebViewClient(new WebViewClient() {
            @Override public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                if (request == null || request.getUrl() == null) return true;
                if (request.isForMainFrame()) {
                    return !allowed(request.getUrl());
                }
                return !allowedSubframe(request.getUrl());
            }

            @Override public void onPageStarted(WebView view, String url, Bitmap favicon) {
                mainFrameFailed = false;
                status = "";
            }

            @Override public void onPageFinished(WebView view, String url) {
                if (mainFrameFailed) return;
                Uri uri = url != null ? Uri.parse(url) : null;
                if (allowed(uri)) {
                    lastUrl = url;
                    status = uri.getHost();
                } else if (status.isEmpty()) {
                    status = "Stopped";
                }
            }

            @Override public void onReceivedError(WebView view, WebResourceRequest request, WebResourceError error) {
                if (request != null && request.isForMainFrame()) {
                    mainFrameFailed = true;
                    status = "Couldn\u2019t load page";
                }
            }

            @Override public void onReceivedSslError(WebView view, SslErrorHandler handler, SslError error) {
                handler.cancel();
                String errUrl = error != null ? error.getUrl() : null;
                String current = view != null ? view.getUrl() : null;
                if (errUrl == null || errUrl.equals(current) || errUrl.equals(lastUrl) || status.isEmpty()) {
                    mainFrameFailed = true;
                    status = "Couldn\u2019t load page";
                }
            }

            @Override public void doUpdateVisitedHistory(WebView view, String url, boolean reload) {
                if (mainFrameFailed) return;
                Uri uri = url != null ? Uri.parse(url) : null;
                if (allowed(uri)) {
                    lastUrl = url;
                    status = uri.getHost();
                }
            }

            @Override public boolean onRenderProcessGone(WebView view, RenderProcessGoneDetail detail) {
                destroy();
                status = "Reload page";
                return true;
            }
        });
        page.setWebChromeClient(new WebChromeClient() {
            @Override public boolean onCreateWindow(WebView view, boolean isDialog, boolean isUserGesture, Message resultMsg) {
                if (container == null || resultMsg == null || !(resultMsg.obj instanceof WebView.WebViewTransport)) {
                    return false;
                }
                closePopup();
                WebView child = new WebView(activity);
                configureSettings(child);
                child.setWebViewClient(new WebViewClient() {
                    @Override public boolean shouldOverrideUrlLoading(WebView v, WebResourceRequest req) {
                        if (req == null || req.getUrl() == null) return true;
                        return req.isForMainFrame() ? !allowed(req.getUrl()) : !allowedSubframe(req.getUrl());
                    }

                    @Override public boolean onRenderProcessGone(WebView v, RenderProcessGoneDetail detail) {
                        closePopup();
                        return true;
                    }
                });
                child.setWebChromeClient(new WebChromeClient() {
                    @Override public void onCloseWindow(WebView window) {
                        closePopup();
                    }
                });
                attachInputListeners(child);
                popup = child;
                container.addView(child, new FrameLayout.LayoutParams(
                        FrameLayout.LayoutParams.MATCH_PARENT,
                        FrameLayout.LayoutParams.MATCH_PARENT));
                WebView.WebViewTransport transport = (WebView.WebViewTransport) resultMsg.obj;
                transport.setWebView(child);
                resultMsg.sendToTarget();
                return true;
            }

            @Override public void onCloseWindow(WebView window) {
                if (window == popup) closePopup();
            }

            @Override public boolean onJsAlert(WebView view, String url, String message, JsResult result) {
                if (activity.isDestroyed() || activity.isFinishing()) {
                    result.cancel();
                    return true;
                }
                new AlertDialog.Builder(activity)
                        .setMessage(message)
                        .setPositiveButton(android.R.string.ok, (d, w) -> result.confirm())
                        .setOnCancelListener(d -> result.cancel())
                        .show();
                return true;
            }

            @Override public boolean onJsConfirm(WebView view, String url, String message, JsResult result) {
                if (activity.isDestroyed() || activity.isFinishing()) {
                    result.cancel();
                    return true;
                }
                new AlertDialog.Builder(activity)
                        .setMessage(message)
                        .setPositiveButton(android.R.string.ok, (d, w) -> result.confirm())
                        .setNegativeButton(android.R.string.cancel, (d, w) -> result.cancel())
                        .setOnCancelListener(d -> result.cancel())
                        .show();
                return true;
            }
        });
        attachInputListeners(page);
        container.addView(page, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));
    }

    private void hideSoftInput() {
        View target = popup != null ? popup : page;
        if (target == null) return;
        try {
            InputMethodManager imm = (InputMethodManager) activity.getSystemService(Context.INPUT_METHOD_SERVICE);
            if (imm != null && target.getWindowToken() != null) {
                imm.hideSoftInputFromWindow(target.getWindowToken(), 0);
            }
        } catch (RuntimeException ignored) {}
    }

    private void focus(boolean active, WebView target) {
        if (container == null || layout == null || !addedToWindow || !visible) return;
        if (active == ((layout.flags & LayoutParams.FLAG_NOT_FOCUSABLE) == 0)) return;
        if (active) {
            layout.flags &= ~LayoutParams.FLAG_NOT_FOCUSABLE;
            try {
                activity.getWindowManager().updateViewLayout(container, layout);
            } catch (RuntimeException ignored) {}
            if (target != null) {
                target.post(target::requestFocus);
            }
        } else {
            layout.flags |= LayoutParams.FLAG_NOT_FOCUSABLE;
            hideSoftInput();
            if (target != null) target.clearFocus();
            try {
                activity.getWindowManager().updateViewLayout(container, layout);
            } catch (RuntimeException ignored) {}
        }
    }

    boolean hasFocus() {
        if (container == null || layout == null || !addedToWindow || !visible) return false;
        if ((layout.flags & LayoutParams.FLAG_NOT_FOCUSABLE) != 0) return false;
        return (popup != null && popup.hasFocus()) || (page != null && page.hasFocus());
    }

    void update(String frame) {
        if (activity.isDestroyed() || activity.isFinishing()) return;
        pendingFrame = null;
        if (frame.isEmpty()) {
            hide();
            return;
        }
        Window window = activity.getWindow();
        View decorView = window != null ? window.getDecorView() : null;
        if (decorView == null) return;
        boolean needAdd = !addedToWindow;
        if (needAdd && decorView.getWindowToken() == null) {
            // Activity window has not attached yet; replay this frame once attached.
            pendingFrame = frame;
            decorView.post(() -> {
                if (pendingFrame != null && !activity.isDestroyed() && !activity.isFinishing()) {
                    String retry = pendingFrame;
                    pendingFrame = null;
                    update(retry);
                }
            });
            return;
        }
        try {
            JSONObject data = new JSONObject(frame);
            JSONArray rect = data.getJSONArray("rect");
            String command = data.getString("command");
            if (page == null || container == null) createPage();
            WindowManager windows = activity.getWindowManager();
            if (needAdd) {
                layout = new LayoutParams(LayoutParams.TYPE_APPLICATION_PANEL,
                        LayoutParams.FLAG_NOT_TOUCH_MODAL | LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH
                        | LayoutParams.FLAG_NOT_FOCUSABLE | LayoutParams.FLAG_LAYOUT_IN_SCREEN
                        | LayoutParams.FLAG_HARDWARE_ACCELERATED, PixelFormat.OPAQUE);
                layout.token = decorView.getWindowToken();
                layout.gravity = Gravity.TOP | Gravity.LEFT;
                layout.softInputMode = LayoutParams.SOFT_INPUT_ADJUST_NOTHING;
                layout.layoutInDisplayCutoutMode = LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    layout.setFitInsetsTypes(0);
                }
            }
            boolean wasHidden = !visible;
            layout.flags &= ~LayoutParams.FLAG_NOT_TOUCHABLE;
            int[] origin = new int[2];
            decorView.getLocationOnScreen(origin);
            layout.x = origin[0] + rect.getInt(0);
            layout.y = origin[1] + rect.getInt(1);
            layout.width = rect.getInt(2);
            layout.height = rect.getInt(3);
            container.setVisibility(View.VISIBLE);
            if (needAdd) {
                windows.addView(container, layout);
                addedToWindow = true;
            } else {
                windows.updateViewLayout(container, layout);
            }
            visible = true;
            if (needAdd || wasHidden) {
                page.onResume();
            }
            switch (command) {
                case "back":
                    if (popup != null) {
                        if (popup.canGoBack()) popup.goBack();
                        else closePopup();
                    } else if (page.canGoBack()) {
                        page.goBack();
                    }
                    break;
                case "forward": if (page.canGoForward()) page.goForward(); break;
                case "stop":
                    page.stopLoading();
                    String current = page.getUrl();
                    String host = current != null ? Uri.parse(current).getHost() : null;
                    status = (host != null && !host.isEmpty()) ? host : "Stopped";
                    break;
                case "reload":
                    String cur = page.getUrl();
                    if ((cur == null || !allowed(Uri.parse(cur))) && lastUrl != null) {
                        page.loadUrl(lastUrl);
                    } else {
                        page.reload();
                    }
                    break;
                default:
                    if (allowed(Uri.parse(command))) {
                        closePopup();
                        lastUrl = command;
                        page.loadUrl(command);
                    }
            }
        } catch (JSONException | RuntimeException e) {
            // A missing or disabled system WebView must not crash the editor.
            destroy();
            status = "Browser unavailable";
        }
    }

    void onPause() {
        if (page != null && addedToWindow && visible) {
            focus(false, popup != null ? popup : page);
            page.onPause();
            if (popup != null) popup.onPause();
        }
    }

    void onResume() {
        if (page != null && addedToWindow && visible) {
            page.onResume();
            if (popup != null) popup.onResume();
        }
    }

    private void hide() {
        if (!addedToWindow || container == null || layout == null) return;
        closePopup();
        hideSoftInput();
        if (page != null) {
            page.clearFocus();
            page.onPause();
        }
        visible = false;
        container.setVisibility(View.GONE);
        layout.flags |= LayoutParams.FLAG_NOT_FOCUSABLE | LayoutParams.FLAG_NOT_TOUCHABLE;
        try {
            activity.getWindowManager().updateViewLayout(container, layout);
        } catch (RuntimeException ignored) {}
    }

    void destroy() {
        pendingFrame = null;
        closePopup();
        hideSoftInput();
        if (addedToWindow && container != null) {
            try {
                activity.getWindowManager().removeViewImmediate(container);
            } catch (RuntimeException ignored) {}
            addedToWindow = false;
        }
        visible = false;
        layout = null;
        if (page != null) {
            page.onPause();
            page.destroy();
            page = null;
        }
        container = null;
    }
}
