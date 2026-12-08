/** A trial pass grants admission before its cancellation day, never on that day.
 * Both arguments are integer day numbers in the same calendar. */
export function admitsTrialPass(day, cancellationDay) {
    return day < cancellationDay;
}
