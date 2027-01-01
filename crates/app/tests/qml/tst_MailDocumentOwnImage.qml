import QtQuick
import Hyperbox.Render
import "../../../ui/tests/support"

// An image that the mail has in its own text (a `data:` URL) stays when the page lays out again at
// another size: the text gets larger, or the page narrower.
Item {
    id: test
    width: 600
    height: 400
    readonly property bool busy: driver.busy
    readonly property string photo: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAMgAAABkCAIAAABM5OhcAAAAzElEQVR42u3SMQ0AAAgEsZeDRCQiCxMMDE2q4HKZLjgXCTAWxsJYYCyMhbHAWBgLY4GxMBbGAmNhLIwFxsJYGAuMhbEwFhgLY2EsMBbGwlhgLIyFscBYGAtjgbEwFsYCY2EsjAXGwlgYC4yFsTAWGAtjYSwwFsbCWGAsjIWxwFgYC2OBsTAWxgJjYSyMBcbCWBgLjIWxMBYYC2NhLDAWxsJYYCyMhbHAWBgLY4GxMBbGAmNhLIyFsVTAWBgLY4GxMBbGAmNhLIwFxuK3BSjf42QqnxGKAAAAAElFTkSuQmCC"

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }

    MailDocument {
        id: page
        width: 500
        height: pageHeight
        html: "<html><body style='margin:0'><p>The dock</p><img src='" + test.photo + "' width='100' height='50'></body></html>"
    }
    StepDriver {
        id: driver
        steps: [
            { what: "the page has its image", until: () => page.measured && page.decodedImages() === 1, then: () => page.textZoom = 1.3 },
            { what: "a larger text", until: () => page.fitScale > 1.2, then: () => {
                  check(page.decodedImages() === 1, "the image is still there: " + page.decodedImages())
                  page.textZoom = 1
                  page.width = 80
              } },
            { what: "a narrow page", until: () => page.fitScale < 0.9, then: () => check(page.decodedImages() === 1, "the image is still there: " + page.decodedImages()) }
        ]
    }
}
