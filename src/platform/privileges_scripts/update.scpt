on run argv
    set cmd to "/bin/sh -c " & quoted form of (item 1 of argv) & " neardesk-update"
    repeat with arg in (items 2 thru -1 of argv)
        set cmd to cmd & " " & quoted form of (contents of arg)
    end repeat
    do shell script cmd with prompt ((item 4 of argv) & " wants to update itself") with administrator privileges
end run
