import QtQuick
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property string address: "Riverside Conference Centre, 42 Harbour Avenue, West Building, Level 3"
    CalendarEventBlock {
        id: block
        width: 140
        height: 100
        timeLabel: "10.00 – 11.30"
        occurrence: ({title: "Workshop", location: test.address})
        colors: ({ink: Theme.fg, fill: Theme.canvas, bar: Theme.fg})
    }
    function labelWith(item, value) {
        if (item.text?.includes(value)) return item
        for (const child of item.children) {
            const found = labelWith(child, value)
            if (found) return found
        }
        return null
    }
    function checkAddress(truncated) {
        const label = labelWith(block.contentItem, address)
        if (!label?.visible || label.truncated !== truncated || label.contentWidth > block.availableWidth)
            throw new Error("Address does not fit the event at width " + block.width)
    }
    StepDriver {
        id: driver
        steps: [
            { what: "a week column elides the address", then: () => { test.checkAddress(true); block.width = 700 } },
            { what: "a wide column shows the full address", then: () => { test.checkAddress(false); block.width = 68 } },
            { what: "an overlapping event elides both lines", then: () => {
                test.checkAddress(true)
                const time = test.labelWith(block.contentItem, block.timeLabel)
                if (!time?.truncated || time.contentWidth > block.availableWidth)
                    throw new Error("Time exceeds its column")
                block.height = 4 + 2 * Theme.text.labelSm.lineHeight
            } },
            { what: "a short event shows only its title and time", then: () => {
                if (!test.labelWith(block.contentItem, block.timeLabel)?.visible
                    || test.labelWith(block.contentItem, test.address)?.visible)
                    throw new Error("A two-line event must reserve its second line for the time")
            } }
        ]
    }
}
