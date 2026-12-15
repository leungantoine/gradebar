import json
from pathlib import Path
import runpy
from unittest import TestCase
from unittest.mock import patch
from xml.etree import ElementTree as XML

from studentvue import Client, PeriodUnavailable, Reply, normalize_gradebook


def api_book(index):
    periods = [{"index": 0, "gradePeriod": "Q1", "startDate": "8/20/2026"},
               {"index": 1, "gradePeriod": "Q2", "startDate": "10/10/2026"}]
    return {"reportingPeriods": periods, "reportingPeriod": periods[index], "courses": []}


def reply(payload):
    return Reply(200, json.dumps(payload).encode())


class PeriodTests(TestCase):
    def setUp(self):
        self.client = Client("https://school.example")
        self.first = normalize_gradebook(api_book(1))["periods"][0]

    def test_json_requests_selected_index_and_rejects_wrong_period(self):
        login = reply({"access_token": "example-token"})
        gradebook = reply({"data": {"traditionalGradebook": api_book(0)}})
        with patch.object(self.client, "request", side_effect=[login, gradebook]) as request:
            book, method = self.client.grades("student", "secret", period=self.first)
        params = json.loads(json.loads(request.call_args.args[1])["arguments"]["request"])
        self.assertEqual(params["reportPeriod"], "0")
        self.assertEqual(book["period_id"], self.first["id"])
        self.assertEqual(method, "JSON")
        wrong_gradebook = reply({"data": {"traditionalGradebook": api_book(1)}})
        with patch.object(self.client, "request", side_effect=[login, wrong_gradebook]):
            with self.assertRaises(PeriodUnavailable):
                self.client.grades("student", "secret", period=self.first)

    def test_soap_extracts_periods_and_requests_index(self):
        inner = ('<Gradebook><ReportingPeriods>'
                 '<ReportPeriod Index="0" GradePeriod="Q1" StartDate="8/20/2026" />'
                 '<ReportPeriod Index="1" GradePeriod="Q2" StartDate="10/10/2026" />'
                 '</ReportingPeriods><ReportingPeriod GradePeriod="Q1" StartDate="8/20/2026" />'
                 '<Courses/></Gradebook>')
        envelope = XML.Element("Envelope")
        XML.SubElement(envelope, "ProcessWebServiceRequestResult").text = inner
        with patch.object(self.client, "request", return_value=Reply(200, XML.tostring(envelope))) as request:
            book = self.client.soap("student", "secret", self.first)
        outgoing = XML.fromstring(request.call_args.args[1])
        params = XML.fromstring(outgoing.find(".//{*}paramStr").text)
        self.assertEqual(params.findtext("ReportPeriod"), "0")
        self.assertEqual(book["period_id"], self.first["id"])
        self.assertEqual(len(book["periods"]), 2)

    def test_portal_uses_requested_grading_group_and_mark(self):
        def group(number):
            return {"GU": f"group{number}", "OrgYearGU": "year", "schoolID": 42,
                    "MarkPeriods": [{"GU": f"mark{number}", "Name": f"Q{number}"}]}
        focus = {"Schools": [{"GradingPeriods": [group(1), group(2)]}]}
        current = {"FocusArgs": {"studentGU": "example", "gradePeriodGU": "group2", "markPeriodGU": "mark2"}}
        page = "PXP.GBFocusData = " + json.dumps(focus) + "; PXP.GBCurrentFocus = " + json.dumps(current) + ";"
        empty = reply({"d": {"Data": {"Classes": []}}})
        with patch.object(self.client, "request", return_value=empty) as request:
            book = self.client.portal_grades(page)
            alternate = self.client.portal_grades(page, book["periods"][0])
        self.assertEqual(book["period"], "Q2")
        self.assertEqual(alternate["period"], "Q1")
        params = json.loads(request.call_args.args[1])["request"]
        self.assertEqual((params["gradingPeriodGU"], params["markPeriodGU"]), ("group1", "mark1"))


    def test_portal_lists_progress_and_semester_as_separate_marks(self):
        group = {"GU": "shared-group", "OrgYearGU": "year", "schoolID": 42, "Name": "P3/S1",
                 "MarkPeriods": [{"GU": "progress", "Name": "P3"}, {"GU": "semester", "Name": "Fall"}]}
        focus = {"Schools": [{"GradingPeriods": [group]}]}
        current = {"FocusArgs": {"studentGU": "example", "gradePeriodGU": "shared-group", "markPeriodGU": "semester"}}
        page = "PXP.GBFocusData = " + json.dumps(focus) + "; PXP.GBCurrentFocus = " + json.dumps(current) + ";"
        with patch.object(self.client, "request", return_value=reply({"d": {"Data": {"Classes": []}}})) as request:
            semester = self.client.portal_grades(page)
            progress = self.client.portal_grades(page, semester["periods"][0])
        self.assertEqual([period["name"] for period in semester["periods"]], ["P3", "S1"])
        self.assertEqual((progress["period"], semester["period"]), ("P3", "S1"))
        self.assertNotEqual(progress["period_id"], semester["period_id"])
        self.assertEqual([json.loads(item.args[1])["request"]["markPeriodGU"] for item in request.call_args_list],
                         ["semester", "progress"])


    def test_json_reuses_one_sign_in_for_multiple_periods(self):
        login = reply({"access_token": "example-token"})
        current = reply({"data": {"traditionalGradebook": api_book(1)}})
        earlier = reply({"data": {"traditionalGradebook": api_book(0)}})
        with patch.object(self.client, "request", side_effect=[login, current, earlier]) as request:
            book, method, fetch = self.client.open_gradebook("student", "secret")
            other = fetch(book["periods"][0])
        self.assertEqual((book["period"], other["period"], method), ("Q2", "Q1", "JSON"))
        self.assertEqual(sum(entry.args[0].endswith("AttemptLogin") for entry in request.call_args_list), 1)


class GradebarStateTests(TestCase):
    @classmethod
    def setUpClass(cls):
        cls.module = runpy.run_path(str(Path(__file__).with_name("gradebar")))["record_book"].__globals__

    def test_rotation_keeps_percent_within_bar_width(self):
        label = self.module["bar_label"]
        width = self.module["width_of"]
        courses = [{"title": "漢字" * 15, "percent": 97.236}, {"title": "Math", "letter": "B"}]
        first, second, again = (label(courses, now) for now in (0, 5, 10))
        self.assertLessEqual(width(first), 18)
        self.assertTrue(first.endswith("97.24%"))
        self.assertTrue(second.startswith("Math"))
        self.assertTrue(second.endswith("B"))
        self.assertEqual(first, again)

    def test_history_migrates_existing_cache_and_separates_periods(self):
        old = {"title": "Math", "teacher": "Teacher", "letter": "B", "percent": 85}
        new = {**old, "letter": "A", "percent": 95}
        state = {"gradebook": {"period": "Q2", "courses": [old]}, "updated": "2026-12-11T12:00:00-08:00"}
        current = {"period": "Q2", "period_id": "q2", "courses": [new]}
        previous = {"period": "Q1", "period_id": "q1", "courses": [old]}
        for book, period in [(current, None), (current, None), (previous, {"id": "q1"})]:
            self.module["record_book"](state, book, period)
        history = next(iter(state["history"]["q2"].values()))
        self.assertEqual([point["percent"] for point in history], [85, 95])
        self.assertIs(state["gradebook"], current)
        self.assertIs(state["period_books"]["q1"]["book"], previous)

    def test_missing_portal_content_preserves_a_previously_cached_title(self):
        item = {"title": "Math", "teacher": "Teacher", "letter": "A", "percent": 95}
        titled = {**item, "assignments": [{"id": "12", "title": "Quadratic Functions"}]}
        state = {"gradebook": {"period": "Q2", "period_id": "q2", "courses": [titled]},
                 "updated": "2026-12-11T12:00:00-08:00"}
        untitled = {**item, "assignments": [{"id": "12", "title": "Title unavailable", "score": "5 / 5"}]}
        new_book = {"period": "Q2", "period_id": "q2", "courses": [untitled]}
        self.module["record_book"](state, new_book)
        self.assertEqual(state["gradebook"]["courses"][0]["assignments"][0],
                         {"id": "12", "title": "Quadratic Functions", "score": "5 / 5"})

    def test_wide_assignment_title_wraps_without_losing_characters(self):
        title = "力学実験観察記録"
        lines = list(self.module["wrap_title"](title, 7))
        self.assertEqual("".join(lines), title)
        self.assertTrue(all(self.module["width_of"](line) <= 7 for line in lines))

    def test_cached_progress_and_semester_stay_adjacent_and_separate(self):
        periods = [{"id": "p3", "name": "P3", "context": "P3/S1", "source": "Portal"},
                   {"id": "s1", "name": "Fall", "context": "P3/S1", "source": "Portal"},
                   {"id": "s2", "name": "Spring", "context": "P6/S2", "source": "Portal"}]
        saved = {"period_id": "p3", "period": "P3", "courses": [{"letter": "B"}]}
        current = {"period_id": "s1", "period": "Fall", "periods": periods, "courses": [{"letter": "A"}]}
        state = {"method": "Portal", "gradebook": current, "period_books": {"p3": {"book": saved}}}
        migrated = self.module["rename_cached_portal_marks"](state)
        choices = self.module["period_choices"](migrated)
        self.assertEqual([(label, context) for _, label, context in choices],
                         [("P3", ""), ("S1 · Current", ""), ("S2", "")])
        self.assertEqual((saved["period"], current["period"]), ("P3", "S1"))
        self.assertEqual((saved["courses"][0]["letter"], current["courses"][0]["letter"]), ("B", "A"))

    def test_pinned_current_period_survives_a_district_rollover(self):
        past = {"id": "s1", "name": "S1", "source": "Portal"}
        new = {"id": "p4", "name": "P4", "source": "Portal"}
        previous_book = {"period": "S1", "period_id": "s1", "courses": [], "periods": [past]}
        current_book = {"period": "P4", "period_id": "p4", "courses": [], "periods": [new]}
        state = {"gradebook": previous_book, "updated": "2026-12-11T12:00:00-08:00", "selected_period": past}
        self.module["record_book"](state, current_book)
        self.assertEqual(self.module["selected_period"](state), past)
        self.assertIs(self.module["selected_snapshot"](state)["book"], previous_book)
        self.assertEqual([label for _, label, _ in self.module["period_choices"](state)], ["P4 · Current", "S1"])

    def test_auto_refresh_off_skips_sign_in(self):
        def unexpected():
            self.fail("A disabled refresh tried to load the account.")
        with patch.dict(self.module, {"auto_refresh_enabled": lambda: False, "read_state": unexpected}):
            self.assertIsNone(self.module["auto_sync"]())

    def test_bulk_refresh_updates_every_period_and_preserves_selection(self):
        from contextlib import nullcontext
        p1 = {"id": "p1", "name": "P1", "source": "Portal"}
        p2 = {"id": "p2", "name": "P2", "source": "Portal"}
        p3 = {"id": "p3", "name": "P3", "source": "Portal"}
        current = {"period": "P2", "period_id": "p2", "courses": [], "periods": [p1, p2, p3]}
        state = {"profile": "sample", "origin": "https://school.example", "username": "student",
                 "method": "Portal", "selected_period": p1, "gradebook": current}
        fetched = []

        def read(period):
            fetched.append(period["id"])
            return {"period": period["name"], "period_id": period["id"], "courses": []}

        class FakeClient:
            def __init__(self, origin):
                pass

            def open_gradebook(self, username, password, method):
                return current, method, read

        with patch.dict(self.module, {"auto_refresh_enabled": lambda: True, "exclusive": lambda *a, **kw: nullcontext(),
                                      "read_state": lambda: state, "save_state": lambda state: None,
                                      "keyring": lambda *a: "mock-password", "Client": FakeClient}):
            self.assertEqual(self.module["auto_sync"](), "Updated 3 grading periods.")
        self.assertEqual(fetched, ["p1", "p3"])
        self.assertEqual(state["selected_period"]["id"], "p1")
        self.assertEqual(set(state["period_books"]), {"p1", "p3"})
