import json
from unittest import TestCase
from unittest.mock import patch
from urllib.parse import parse_qs

from studentvue import BrowserRequired, Client, LOGIN_PAGE, Reply, Rejected, api_categories, portal_categories, published_class_charts


def reply(payload, status=200):
    return Reply(status, json.dumps(payload).encode())


class AuthenticationTests(TestCase):
    def setUp(self):
        self.client = Client("https://school.example/PXP2_Login_Student.aspx")

    def test_json_credentials_and_bearer_have_separate_requests(self):
        response = {"data": {"traditionalGradebook": {
            "reportingPeriod": {"gradePeriod": "Q2"},
            "courses": [{"title": "Chemistry", "marks": [{
                "calculatedScoreString": "A", "calculatedScoreRaw": "96.4",
                "assignments": [{"measure": "Lab", "points": "24 / 25"}],
            }]}],
        }}}
        with patch.object(self.client, "request", side_effect=[reply({"access_token": "example"}), reply(response)]) as request:
            book, method = self.client.grades("student", "secret")
        self.assertEqual(method, "JSON")
        self.assertEqual(book["courses"][0]["percent"], 96.4)
        self.assertEqual(book["courses"][0]["assignments"][0]["title"], "Lab")
        login, gradebook = [entry.args for entry in request.call_args_list]
        self.assertEqual(login[2]["Authorization"], "Basic c3R1ZGVudDpzZWNyZXQ=")
        self.assertNotIn(b"secret", login[1])
        self.assertEqual(gradebook[2]["Authorization"], "Bearer example")

    def test_rejected_login_never_reaches_fallbacks(self):
        with patch.object(self.client, "request", return_value=reply({"error": {"message": "Invalid username or password"}})) as request:
            with self.assertRaises(Rejected):
                self.client.grades("student", "secret")
        request.assert_called_once()

    def test_unavailable_json_uses_ordinary_legacy_soap(self):
        escaped = b"&lt;Gradebook&gt;&lt;ReportingPeriod GradePeriod='Q2'/&gt;&lt;Courses&gt;&lt;Course Title='Math' /&gt;&lt;/Courses&gt;&lt;/Gradebook&gt;"
        soap = Reply(200, b"<Envelope><ProcessWebServiceRequestResult>" + escaped + b"</ProcessWebServiceRequestResult></Envelope>")
        with patch.object(self.client, "request", side_effect=[reply({}, 404), soap]) as request:
            book, method = self.client.grades("student", "a<b")
        self.assertEqual(method, "SOAP")
        self.assertEqual(book["courses"][0]["title"], "Math")
        self.assertIn(b"<password>a&lt;b</password>", request.call_args.args[1])

    def test_app_gate_uses_district_form_and_hidden_tokens(self):
        form = (
            b'<form method="post" action="/signin"><input type="hidden" name="state" value="a&amp;b">'
            b'<input name="user"><input name="pass" type="password"><input type="submit" name="go" value="Sign in"></form>'
        )
        focus = {"Schools": [{"GradingPeriods": [{
            "GU": "grading", "OrgYearGU": "year", "schoolID": "school", "defaultFocus": True,
            "MarkPeriods": [{"GU": "mark", "Name": "S1"}],
        }]}]}
        html = ("PXP.GBFocusData = " + json.dumps(focus) +
                '; PXP.GBCurrentFocus = {"FocusArgs":{"studentGU":"student-guid"}};')
        responses = [
            reply({"error": {"code": "UPD5304"}}, 403), Reply(200, form), Reply(302, b"", "/home"),
            Reply(200, html.encode()),
            reply({"d": {"Data": {"Classes": [{"Name": "Math", "ID": "class", "ClassDetailControl": "control"}]}}}),
            reply({"d": {"FOCUS_KEY": "focus-key"}}),
            reply({"classGrades": [{"calculatedMark": "A", "maxValue": 100, "totalWeightedPercentage": 95}]}),
        ]
        with patch.object(self.client, "request", side_effect=responses) as request:
            book, method = self.client.grades("student", "a&b")
        self.assertEqual(method, "Portal")
        self.assertEqual(book["courses"][0]["percent"], 95)
        self.assertEqual(request.call_args_list[1].args, (LOGIN_PAGE,))
        path, form_data, _ = request.call_args_list[2].args
        self.assertEqual(path, "/signin")
        self.assertEqual(parse_qs(form_data.decode()), {"state": ["a&b"], "user": ["student"], "pass": ["a&b"], "go": ["Sign in"]})
        self.assertEqual(request.call_args.args[2]["FOCUS_KEY"], "focus-key")

    def test_foreign_form_action_never_receives_credentials(self):
        form = b'<form method="post" action="https://outside.example/"><input name="user"><input name="pass" type="password"></form>'
        with patch.object(self.client, "request", return_value=Reply(200, form)) as request:
            with self.assertRaises(BrowserRequired):
                self.client.grades("student", "secret", preferred="Portal")
        request.assert_called_once_with(LOGIN_PAGE)

    def test_portal_matches_course_titles_to_visible_grade_rows(self):
        focus = {"Schools": [{"GradingPeriods": [{
            "GU": "grading", "OrgYearGU": "year", "schoolID": "school",
            "MarkPeriods": [{"GU": "mark", "Name": "S1"}],
        }]}]}
        html = ("PXP.GBFocusData = " + json.dumps(focus) +
                '; PXP.GBCurrentFocus = {"FocusArgs":{"studentGU":"student-guid"}};')
        grade_rows = [
            {"gradeBookId": 12, "category": "Labs", "score": 0, "maxValue": 25, "dueDate": "2026-12-11T00:00:00"},
            {"gradeBookId": 21, "category": "Classwork", "title": "Teacher-provided title"},
            {"gradeBookId": 22, "hideInPortal": True},
            {"gradeBookId": 23, "category": "Homework"},
        ]
        content = {"responseData": {"data": [{"items": [
            {"itemID": "12", "itemType": "CalendarEvent", "title": "Unrelated event"},
            {"itemID": "12", "itemType": "GradeBookItem", "title": "Motion and Energy Lab"},
            {"itemID": "22", "itemType": "GradeBookItem", "title": "Hidden assignment"},
        ]}]}}
        responses = [
            reply({"d": {"Data": {"Classes": [{"Name": "Physics", "ID": "class", "ClassDetailControl": "control"}]}}}),
            reply({"d": {"FOCUS_KEY": "focus-key"}}),
            reply({"assignments": grade_rows}),
            reply(content),
        ]
        with patch.object(self.client, "request", side_effect=responses) as request:
            book = self.client.portal_grades(html)
        assignments = book["courses"][0]["assignments"]
        self.assertEqual([item["title"] for item in assignments],
                         ["Motion and Energy Lab", "Teacher-provided title", "Title unavailable"])
        self.assertEqual(assignments[0]["score"], "0 / 25")
        self.assertEqual(assignments[0]["date"], "2026-12-11")
        self.assertTrue(request.call_args.args[0].endswith("pxp.course.content.items-LoadWithOptions"))
        self.assertEqual(request.call_args.args[2]["FOCUS_KEY"], "focus-key")

    def test_portal_categories_use_teacher_weights_and_preserve_zero_scores(self):
        data = {
            "isAssignmentWeightingOn": True,
            "measureTypes": [
                {"id": 1, "name": "Tests", "weight": 70},
                {"id": 2, "name": "Homework", "weight": 20},
                {"id": 3, "name": "Final", "weight": 10},
            ],
            "measureTypeGrades": [
                {"measureTypeId": "1", "points": 0, "pointsPossible": 40, "measureTypeWeight": 75},
                {"measureTypeId": 2, "points": 81, "pointsPossible": 90},
            ],
        }
        self.assertEqual(portal_categories(data), [
            {"name": "Tests", "weight": 70, "points": 0, "possible": 40},
            {"name": "Homework", "weight": 20, "points": 81, "possible": 90},
            {"name": "Final", "weight": 10, "points": None, "possible": None},
        ])
        data["isAssignmentWeightingOn"] = False
        self.assertEqual([category["weight"] for category in portal_categories(data)], [None, None])

    def test_grade_calculation_summary_handles_mobile_and_legacy_shapes(self):
        row = {"Type": "Labs", "Weight": "50", "Points": "45", "PointsPossible": "50"}
        total = {"Type": "Total", "Points": "45", "PointsPossible": "50"}
        expected = [{"name": "Labs", "weight": 50, "points": 45, "possible": 50}]
        for summary in [{"AssignmentGradeCalc": [row, total]},
                        [{"AssignmentGradeCalcs": [{"AssignmentGradeCalc": [row, total]}]}]]:
            with self.subTest(summary=summary):
                self.assertEqual(api_categories({"gradecalculationsummary": summary}), expected)

    def test_class_chart_reads_only_published_counts_from_the_last_list(self):
        page = """
        <script>PXP.ShowClassGrades = true;</script>
        <div class="gb-gradebook">
          <div class="gb-class-row" data-guid="{COURSE-1}" data-mark-gu="period-1">
            <ul><li><span class="mark">A</span><span class="mark-count">99</span></li></ul>
            <td><ul>
              <li><span class="mark"><b>A</b></span><span class="mark-count">6</span></li>
              <li><span class="mark">B+</span><span class="mark-count">4</span></li>
              <li><span class="mark">F</span><span class="mark-count">0</span></li>
            </ul></td>
          </div>
          <div class="gb-class-row" data-guid="COURSE-1" data-mark-gu="period-2">
            <ul><li><span class="mark">C</span><span class="mark-count">11</span></li></ul>
          </div>
        </div>
        """
        self.assertEqual(published_class_charts(page), {
            ("course-1", "period-1"): [{"mark": "A", "share": 6}, {"mark": "B+", "share": 4}, {"mark": "F", "share": 0}],
            ("course-1", "period-2"): [{"mark": "C", "share": 11}],
        })
        self.assertIsNone(published_class_charts(page.replace("true", "false")))

    def test_course_only_uses_class_chart_for_the_requested_mark(self):
        period = {"GU": "grading", "OrgYearGU": "year", "schoolID": "school", "Name": "P3/S1",
                  "MarkPeriods": [{"GU": "p3", "Name": "P3"}, {"GU": "s1", "Name": "Fall"}]}
        focus = {"Schools": [{"GradingPeriods": [period]}]}
        html = ("PXP.GBFocusData = " + json.dumps(focus) +
                '; PXP.GBCurrentFocus = {"FocusArgs":{"studentGU":"student-guid","gradePeriodGU":"grading","markPeriodGU":"s1"}};')
        chart = {("course", "s1"): [{"mark": "A", "share": 3}], ("course", "p3"): [{"mark": "B", "share": 4}]}
        def web_reply(path, body, headers):
            if path.endswith("GradebookFocusClassInfo"):
                return reply({"d": {"Data": {"Classes": [{"Name": "Physics", "ID": "COURSE", "ClassDetailControl": "control"}]}}})
            if path.endswith("LoadControl"):
                return reply({"d": {"FOCUS_KEY": "focus-key"}})
            return reply({"classGrades": [{"calculatedMark": "A"}]})
        with patch.object(self.client, "request", side_effect=web_reply):
            s1 = self.client.portal_grades(html, charts=chart)
            p3 = self.client.portal_grades(html, s1["periods"][0], chart)
        self.assertEqual(s1["courses"][0]["class_distribution"], [{"mark": "A", "share": 3}])
        self.assertEqual(p3["courses"][0]["class_distribution"], [{"mark": "B", "share": 4}])

    def test_class_chart_shares_match_the_portals_rounded_values(self):
        scope = __import__("runpy").run_path(str(__import__("pathlib").Path(__file__).with_name("gradebar")))
        course = {"class_distribution": [{"mark": "A", "share": 70}, {"mark": "B", "count": 29}]}
        rendered = "\n".join(scope["class_distribution_rows"](course, 65))
        self.assertIn("70%", rendered)
        self.assertIn("29%", rendered)
