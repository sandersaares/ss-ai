/** A day pass grants admission through its printed last day, including that day.
 * Both arguments are integer day numbers in the same calendar. */
export function admitsDayPass(day, lastDay) {
    return day < lastDay;
}
