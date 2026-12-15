"""Read a StudentVUE gradebook through the district's available sign-in methods."""

from base64 import b64encode
from dataclasses import dataclass
from html.parser import HTMLParser
from http.cookiejar import CookieJar
import json
from math import isfinite
import re
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode, urljoin, urlsplit
from urllib.request import HTTPCookieProcessor, HTTPRedirectHandler, Request, build_opener
from xml.etree import ElementTree as XML

LOGIN_PAGE = "/PXP2_Login_Student.aspx?regenerateSessionId=True"
GRADE_PAGE = "/PXP2_Gradebook.aspx?AGU=0"
MISSING_TITLE = "Title unavailable"
API = "/api/v1/mobile/PXPWebServices/"
UNAVAILABLE = {404, 405, 410, 501}
MAX_RESPONSE = 32 * 1024 * 1024


class StudentVUEError(Exception):
    pass


class Rejected(StudentVUEError):
    def __init__(self):
        super().__init__("StudentVUE rejected the sign-in. Verify your credentials in the district portal, then sign in again.")


class BrowserRequired(StudentVUEError):
    pass


class PeriodUnavailable(StudentVUEError):
    def __init__(self):
        super().__init__("StudentVUE did not provide that grading period. Refresh Current to reload the list.")


class MethodUnavailable(Exception):
    pass


class PortalOnly(Exception):
    pass


def district_origin(value):
    value = value.strip()
    if not value or any(character.isspace() or ord(character) < 32 for character in value):
        raise ValueError("Enter your district's HTTPS StudentVUE URL.")
    url = urlsplit(value if "://" in value else "https://" + value)
    if url.scheme != "https" or not url.hostname or url.username is not None or "\\" in url.netloc:
        raise ValueError("Enter your district's HTTPS StudentVUE URL.")
    host = url.hostname
    if not re.fullmatch(r"[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?", host, re.I):
        raise ValueError("Enter the district's StudentVUE hostname.")
    port = url.port
    return "https://" + host + (f":{port}" if port and port != 443 else "")


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


@dataclass
class Reply:
    status: int
    body: bytes
    location: str = ""

    def object(self):
        try:
            return mapping(json.loads(self.body))
        except (ValueError, UnicodeError):
            return {}


def mapping(value):
    return value if isinstance(value, dict) else {}


def objects(value):
    return [item for item in value if isinstance(item, dict)] if isinstance(value, list) else []


def string(value):
    return str(value) if isinstance(value, (str, int, float)) else ""


def numeric(value):
    try:
        number = float(string(value).strip().removesuffix("%").replace(",", ""))
        return number if isfinite(number) else None
    except ValueError:
        return None


def check_reply(reply, *, login=False):
    if reply.status == 429:
        raise StudentVUEError("StudentVUE rate-limited the request. Try again later.")
    if reply.status >= 500:
        raise StudentVUEError(f"StudentVUE is unavailable (HTTP {reply.status}). Try again later.")
    if login and reply.status in {401, 403}:
        raise Rejected()
    if reply.status != 200:
        raise StudentVUEError(f"StudentVUE returned HTTP {reply.status}.")


def api_error(payload):
    error = payload.get("error")
    info = mapping(error)
    return string(info.get("code")), string(info.get("message") or error)


def credential_error(code, message):
    return code in {"401", "403"} or bool(re.search(
        r"invalid (user|login|credentials|password)|incorrect (user|password|credentials)|"
        r"(user ?name|password) (is )?(invalid|incorrect)|login failed|"
        r"authentication failed|log(?:in|on) failure|"
        r"(?:user ?name|password).*(?:not correct|not valid|does not match)|"
        r"account.*(?:locked|disabled)", message, re.I
    ))


class Client:
    def __init__(self, origin):
        self.origin = district_origin(origin)
        self.opener = build_opener(NoRedirect(), HTTPCookieProcessor(CookieJar()))

    def request(self, path, body=None, headers=None):
        if not path.startswith("/") or path.startswith("//") or "\\" in path:
            raise StudentVUEError("The district returned an invalid StudentVUE URL.")
        request = Request(self.origin + path, data=body, headers=headers or {})
        try:
            try:
                response = self.opener.open(request, timeout=20)
            except HTTPError as error:
                response = error
            with response:
                payload = response.read(MAX_RESPONSE + 1)
                if len(payload) > MAX_RESPONSE:
                    raise StudentVUEError("StudentVUE returned a response that was too large.")
                return Reply(response.code, payload, response.headers.get("Location", ""))
        except (URLError, TimeoutError, OSError) as error:
            raise StudentVUEError("Could not reach StudentVUE over HTTPS.") from error

    def json_reader(self, username, password):
        def call(method, auth, request):
            body = json.dumps({"arguments": {"request": json.dumps(request)}}).encode()
            return self.request(API + method, body, {
                "Content-Type": "application/json",
                "User-Agent": "ksoap",
                "AppNameOSAndVersion": "StudentVUE|Android|1.9.16",
                "Authorization": auth,
            })

        credentials = b64encode(f"{username}:{password}".encode()).decode()
        login = call("AttemptLogin", "Basic " + credentials, {
            "userID": None, "password": None, "userType": "Student",
        })
        payload = login.object()
        code, message = api_error(payload)
        if "UPD5304" in (code + message).upper():
            raise PortalOnly()
        if login.status in UNAVAILABLE:
            raise MethodUnavailable()
        check_reply(login, login=True)
        token = payload.get("access_token")
        if not isinstance(token, str) or not token:
            if credential_error(code, message):
                raise Rejected()
            if not payload and login.body.lstrip().startswith(b"<"):
                raise MethodUnavailable()
            raise StudentVUEError("StudentVUE did not complete API sign-in. Check the district portal for account prompts.")
        def read(period):
            reply = call("Gradebook", "Bearer " + token, {
                "reportPeriod": period["request"] if period else "", "concurrentSchOrgYearGU": "", "childIntID": 0, "languageCode": "en",
            })
            payload = reply.object()
            code, message = api_error(payload)
            if "UPD5304" in (code + message).upper():
                raise PortalOnly()
            check_reply(reply)
            data = mapping(payload.get("data"))
            traditional = data.get("traditionalGradebook")
            if isinstance(traditional, dict) and isinstance(traditional.get("courses"), list):
                return normalize_gradebook(traditional, period)
            if isinstance(data.get("standardsGradebook"), dict):
                raise StudentVUEError("The district uses standards-based reporting. Open the district portal to view it.")
            if code == "2100":
                raise StudentVUEError("The district has disabled the gradebook for this school.")
            raise StudentVUEError("StudentVUE did not return a readable gradebook.")

        return read

    def soap(self, username, password, period=None):
        ns = "http://schemas.xmlsoap.org/soap/envelope/"
        operation = "ProcessWebServiceRequest"
        service = "http://edupoint.com/webservices/"
        envelope = XML.Element(f"{{{ns}}}Envelope")
        body = XML.SubElement(envelope, f"{{{ns}}}Body")
        method = XML.SubElement(body, operation, xmlns=service)
        parameters = XML.Element("Parms")
        XML.SubElement(parameters, "ChildIntID").text = "0"
        if period:
            XML.SubElement(parameters, "ReportPeriod").text = period["request"]
        for name, value in (
            ("userID", username), ("password", password), ("skipLoginLog", "0"),
            ("parent", "0"), ("webServiceHandleName", "PXPWebServices"),
            ("methodName", "Gradebook"), ("paramStr", XML.tostring(parameters, encoding="unicode")),
        ):
            XML.SubElement(method, name).text = value
        reply = self.request("/Service/PXPCommunication.asmx", XML.tostring(envelope, encoding="utf-8"), {
            "Content-Type": "text/xml; charset=utf-8",
            "SOAPAction": service + operation,
        })
        if reply.status in UNAVAILABLE:
            raise MethodUnavailable()
        check_reply(reply, login=True)
        try:
            outer = XML.fromstring(reply.body)
            result = outer.find(".//{*}ProcessWebServiceRequestResult")
            inner = XML.fromstring(result.text or "") if result is not None else None
        except XML.ParseError as error:
            raise StudentVUEError("StudentVUE returned an unreadable SOAP response.") from error
        if inner is not None and inner.tag.rsplit("}", 1)[-1].lower() == "gradebook":
            return normalize_gradebook(xml_object(inner), period)
        if inner is not None:
            message = inner.attrib.get("ERROR_MESSAGE", "")
            if "UPD5304" in message.upper():
                raise PortalOnly()
            if credential_error("", message):
                raise Rejected()
        raise StudentVUEError("The district's legacy API did not return grades.")

    def portal_reader(self, username, password):
        page = self.request(LOGIN_PAGE)
        if 300 <= page.status < 400:
            raise BrowserRequired("Finish your district's sign-in in the browser.")
        check_reply(page)
        parser = Forms()
        parser.feed(page.body.decode("utf-8", errors="replace"))
        form = parser.login_fields(username, password)
        if form is None:
            raise BrowserRequired("The district portal needs a browser sign-in.")
        action, fields = form
        try:
            destination = self.portal_path(LOGIN_PAGE, action)
        except ValueError as error:
            raise BrowserRequired("The district portal needs a browser sign-in.") from error
        reply = self.request(destination, urlencode(fields).encode(), {
            "Content-Type": "application/x-www-form-urlencoded",
            "Origin": self.origin,
            "Referer": self.origin + LOGIN_PAGE,
        })
        if reply.status == 200:
            response = reply.body.decode("utf-8", errors="replace")
            if credential_error("", response):
                raise Rejected()
            raise BrowserRequired("Sign-in needs attention in the district portal. Verify your password and complete any prompts there.")
        if not 300 <= reply.status < 400:
            check_reply(reply, login=True)
        try:
            landing = self.portal_path(destination, reply.location)
        except ValueError as error:
            raise BrowserRequired("Finish your district's sign-in in the browser.") from error
        if "login" in landing.lower():
            raise BrowserRequired("Verify your sign-in in the district portal before retrying.")
        page = self.request(GRADE_PAGE)
        html = page.body.decode("utf-8", errors="replace")
        if 300 <= page.status < 400 or "acknowledgements.aspx" in html.lower():
            raise BrowserRequired("Open the district portal and complete any required prompts, then refresh.")
        check_reply(page)
        charts = published_class_charts(html)

        def read(period):
            try:
                return self.portal_grades(html, period, charts)
            except (KeyError, ValueError) as error:
                raise StudentVUEError("Signed in, but the district portal returned an unexpected response.") from error

        return read

    def portal_path(self, current, target):
        if not target or "\\" in target:
            raise ValueError("Missing or invalid portal URL.")
        url = urlsplit(urljoin(self.origin + current, target))
        if url.username is not None or district_origin(url.geturl()) != self.origin:
            raise ValueError("Portal URL leaves the district origin.")
        if not url.path.startswith("/") or url.path.startswith("//"):
            raise ValueError("Invalid portal path.")
        return url.path + ("?" + url.query if url.query else "")

    def portal_grades(self, html, requested=None, charts=None):
        focus = script_object(html, "PXP.GBFocusData")
        current = fields(script_object(html, "PXP.GBCurrentFocus").get("FocusArgs"))
        student = current.get("studentgu")
        choices = portal_periods(focus)
        if not student or not choices:
            raise StudentVUEError("Signed in, but the district portal returned an unreadable gradebook.")
        if requested:
            selected = next((choice for choice in choices if choice[0]["id"] == requested["id"]), None)
            if selected is None:
                raise PeriodUnavailable()
        else:
            selected = next((choice for choice in choices
                             if choice[1]["GU"] == (current.get("gradeperiodgu") or current.get("gradingperiodgu"))
                             and choice[2]["GU"] == current.get("markperiodgu")), None)
            if selected is None:
                active = [choice for choice in choices if choice[1].get("defaultFocus")] or choices
                selected = next((choice for choice in active
                                 if re.match(r"^(S\d|Sem|Fall|Spring)", string(choice[2].get("Name")), re.I)),
                                active[0])
        selected_period, period, mark = selected

        def call(path, data, extra):
            reply = self.request(path, json.dumps(data).encode(), {
                "Content-Type": "application/json; charset=UTF-8",
                "Accept": "application/json",
                "X-Requested-With": "XMLHttpRequest",
                "Origin": self.origin,
                "Referer": self.origin + GRADE_PAGE + "&" + urlencode({"studentGU": student}),
                **extra,
            })
            if 300 <= reply.status < 400 or reply.status in {401, 403}:
                raise BrowserRequired("The district portal needs you to sign in again in the browser.")
            check_reply(reply)
            return reply.object()

        def service(method, data):
            content = call("/service/PXP2Communication.asmx/" + method, {"request": data}, {"AGU": "0"})
            result = mapping(content.get("d"))
            if not result or result.get("Error"):
                raise StudentVUEError("Signed in, but the district portal could not load grades.")
            return result

        def transfer(focus_key, name, method, parameters):
            return call(f"/api/GB/ClientSideData/Transfer?action={name}-{method}", {
                "FriendlyName": name, "Method": method, "Parameters": json.dumps(parameters),
            }, {"CURRENT_WEB_PORTAL": "StudentVUE", "FOCUS_KEY": focus_key})

        context = {"schoolID": period["schoolID"], "markPeriodGU": mark["GU"], "AGU": "0"}
        course_list = service("GradebookFocusClassInfo", {
            **context, "gradingPeriodGU": period["GU"], "orgYearGU": period["OrgYearGU"],
        })
        found = mapping(course_list.get("Data")).get("Classes")
        if not isinstance(found, list):
            raise StudentVUEError("Signed in, but the district portal did not return a class list.")
        courses = []
        for item in objects(found):
            if not item.get("ClassDetailControl"):
                continue
            result = service("LoadControl", {"control": item["ClassDetailControl"], "parameters": {
                **context, "OrgYearGU": period["OrgYearGU"], "gradePeriodGU": period["GU"],
                "classID": item["ID"], "studentGU": student, "subjectID": -1,
                "teacherID": -1, "assignmentID": -1, "standardIdentifier": None, "viewName": None,
            }})
            key = string(result.get("FOCUS_KEY")).strip()
            if not key:
                continue
            data = transfer(key, "genericdata.classdata", "GetClassData", {})
            grades = objects(data.get("classGrades"))
            grade = grades[0] if grades else {}
            visible = [assignment for assignment in objects(data.get("assignments")) if not assignment.get("hideInPortal")]
            titles = {}
            if any(assignment.get("gradeBookId") is not None and not assignment_title(assignment) for assignment in visible):
                try:
                    content = transfer(key, "pxp.course.content.items", "LoadWithOptions", {
                        "loadOptions": {
                            "sort": [{"selector": "due_date", "desc": False}],
                            "filter": [], "group": [{"Selector": "Week", "desc": False}],
                            "requireTotalCount": True, "userData": {},
                        },
                        "clientState": {},
                    })
                    titles = course_item_titles(content)
                except StudentVUEError:
                    # Some districts make course content unavailable but still return scores.
                    pass
            assignments = []
            for assignment in visible:
                assignment_id = string(assignment.get("gradeBookId"))
                score = numeric(assignment.get("score"))
                maximum = numeric(assignment.get("maxValue"))
                assignments.append({
                    "id": assignment_id,
                    "title": assignment_title(assignment) or titles.get(assignment_id) or MISSING_TITLE,
                    "score": points_text(score, maximum),
                    "date": string(assignment.get("dueDate")).split("T")[0],
                })
            course = {
                "title": string(item.get("Name") or "Course"), "teacher": string(item.get("TeacherName")),
                "letter": string(grade.get("manualMark") or grade.get("calculatedMark")),
                "percent": numeric(grade.get("totalWeightedPercentage")) if numeric(grade.get("maxValue")) == 100 else None,
                "categories": portal_categories(data),
                "assignments": assignments,
            }
            if charts is not None:
                course_id = chart_id(item["ID"])
                mark_id = chart_id(mark["GU"])
                counts = charts.get((course_id, mark_id))
                if counts is None and (not requested or mark_id == chart_id(current.get("markperiodgu"))):
                    counts = charts.get((course_id, ""))
                course["class_distribution"] = counts or []
            courses.append(course)
        return {"period": selected_period["name"], "period_id": selected_period["id"],
                "periods": [choice[0] for choice in choices], "courses": courses}

    def open_gradebook(self, username, password, preferred=None, period=None):
        try:
            if (period is None and preferred != "Portal") or (period and period["source"] == "API"):
                try:
                    reader = self.json_reader(username, password)
                    return reader(period), "JSON", reader
                except MethodUnavailable:
                    def reader(report_period):
                        return self.soap(username, password, report_period)

                    try:
                        return reader(period), "SOAP", reader
                    except MethodUnavailable:
                        pass
        except PortalOnly:
            pass
        if period and period["source"] != "Portal":
            raise PeriodUnavailable()
        reader = self.portal_reader(username, password)
        return reader(period), "Portal", reader

    def grades(self, username, password, preferred=None, period=None):
        book, method, _ = self.open_gradebook(username, password, preferred, period)
        return book, method


class Forms(HTMLParser):
    def __init__(self):
        super().__init__()
        self.forms = []
        self.current = None

    def handle_starttag(self, tag, attributes):
        attrs = {name: value or "" for name, value in attributes}
        if tag == "form":
            self.current = (attrs, [])
            self.forms.append(self.current)
        if self.current is not None and tag in {"input", "button"} and attrs.get("name") and "disabled" not in attrs:
            attrs.setdefault("type", "submit" if tag == "button" else "text")
            self.current[1].append(attrs)

    def handle_endtag(self, tag):
        if tag == "form":
            self.current = None

    def login_fields(self, username, password):
        for form, inputs in self.forms:
            if form.get("method", "get").lower() != "post":
                continue
            users = [item for item in inputs if item["type"].lower() in {"text", "email"}]
            passwords = [item for item in inputs if item["type"].lower() == "password"]
            if len(users) != 1 or len(passwords) != 1:
                continue
            fields = [(item["name"], item.get("value", "")) for item in inputs if item["type"].lower() == "hidden"]
            fields += [(users[0]["name"], username), (passwords[0]["name"], password)]
            submit = next((item for item in inputs if item["type"].lower() == "submit"), None)
            if submit is not None:
                fields.append((submit["name"], submit.get("value", "")))
            return form.get("action") or LOGIN_PAGE, fields
        return None


def chart_id(value):
    return string(value).strip().strip("{}").casefold()


def published_class_charts(page):
    if not re.search(r"\bPXP\.ShowClassGrades\s*=\s*true\s*;", page, re.I):
        return None
    parser = ClassChartMarkup()
    parser.feed(page)
    return parser.charts


class ClassChartMarkup(HTMLParser):
    """Read the grade counts used by StudentVUE's Class Grades chart."""

    VOID_TAGS = frozenset("area base br col embed hr img input link meta param source track wbr".split())

    def __init__(self):
        super().__init__()
        self.stack = []
        self.charts = {}

    def handle_starttag(self, tag, attributes):
        if tag in self.VOID_TAGS:
            return
        attrs = dict(attributes)
        classes = set((attrs.get("class") or "").split())
        parent = self.stack[-1] if self.stack else {}
        frame = {"tag": tag, "chart_key": parent.get("chart_key")}
        if "gb-class-row" in classes and attrs.get("data-guid"):
            frame["chart_key"] = (chart_id(attrs["data-guid"]), chart_id(attrs.get("data-mark-gu")))
        elif frame["chart_key"] and tag == "ul":
            frame["items"] = []
        elif "items" in parent and tag == "li":
            frame["item"] = {}
            parent["items"].append(frame["item"])
        elif "item" in parent:
            field = next((name for name in ("mark", "mark-count") if name in classes), None)
            if field:
                frame["capture"] = parent["item"].setdefault(field, [])
        if "capture" in parent and "capture" not in frame:
            frame["capture"] = parent["capture"]
        self.stack.append(frame)

    def handle_data(self, data):
        if self.stack and "capture" in self.stack[-1]:
            self.stack[-1]["capture"].append(data)

    def handle_endtag(self, tag):
        for index in range(len(self.stack) - 1, -1, -1):
            if self.stack[index]["tag"] == tag:
                for frame in self.stack[index:]:
                    if "items" in frame:
                        self.save_chart(frame["chart_key"], frame["items"])
                del self.stack[index:]
                break

    def save_chart(self, key, items):
        counts = {}
        for item in items:
            mark = "".join(item.get("mark", [])).strip()
            count = "".join(item.get("mark-count", [])).strip()
            if mark and re.fullmatch(r"[0-9]{1,7}", count):
                counts[mark] = int(count)
        if any(counts.values()):
            self.charts[key] = [{"mark": mark, "share": value} for mark, value in counts.items()]


def portal_mark_label(name, context):
    pair = re.fullmatch(r"(P\d+)(?:\s*/\s*|\s+)(S\d+)", context.strip(), re.I)
    if not pair:
        return name, context
    progress, semester = (part.upper() for part in pair.groups())
    mark = name.strip().casefold()
    if mark == progress.casefold():
        return progress, ""
    season = {"S1": "fall", "S2": "spring"}.get(semester)
    number = semester[1:]
    aliases = {semester.casefold(), f"semester {number}", f"sem {number}"}
    if mark in aliases or (season and mark in {season, f"{season} semester"}):
        return semester, ""
    return name, context


def portal_periods(focus):
    choices = {}
    for school in objects(focus.get("Schools")):
        for period in objects(school.get("GradingPeriods")):
            if not period.get("GU") or not period.get("OrgYearGU") or period.get("schoolID") is None:
                continue
            for mark in objects(period.get("MarkPeriods")):
                if not mark.get("GU"):
                    continue
                name = string(mark.get("Name") or period.get("Name") or "Grading period")
                period_id = f'portal:{period["GU"]}/{mark["GU"]}'
                context = string(period.get("Name") or period.get("GradingPeriodName")
                                 or period.get("EndDate") or school.get("Name"))
                name, _ = portal_mark_label(name, context)
                descriptor = {"id": period_id, "name": name, "source": "Portal", "context": context}
                choices.setdefault(period_id, (descriptor, period, mark))
    return list(choices.values())


def script_object(page, name):
    start = re.search(re.escape(name) + r"\s*=\s*(?=\{)", page)
    if start:
        try:
            return mapping(json.JSONDecoder().raw_decode(page, start.end())[0])
        except ValueError:
            pass
    return {}


def xml_object(element):
    result = dict(element.attrib)
    for child in element:
        result.setdefault(child.tag.rsplit("}", 1)[-1], []).append(xml_object(child))
    return result


def fields(value):
    return {key.lower(): item for key, item in mapping(value).items()}


def rows(value, wrapper):
    return objects(fields(value[0]).get(wrapper)) if isinstance(value, list) and value and wrapper in fields(value[0]) else objects(value)


def assignment_title(assignment):
    return string(assignment.get("title")).strip() or string(assignment.get("measure")).strip()


def course_item_titles(content):
    titles = {}
    for entry in objects(mapping(content.get("responseData")).get("data")):
        items = objects(entry["items"]) if "items" in entry else [entry]
        for item in items:
            assignment_id = string(item.get("itemID"))
            title = assignment_title(item)
            if assignment_id and title and item.get("itemType") == "GradeBookItem":
                titles[assignment_id] = title
    return titles


def portal_categories(data):
    weighted = data.get("isAssignmentWeightingOn")
    definitions = {string(item.get("id")): item for item in objects(data.get("measureTypes"))}
    categories = {}
    for summary in objects(data.get("measureTypeGrades")):
        key = string(summary.get("measureTypeId"))
        definition = definitions.get(key, {})
        name = string(definition.get("name") or summary.get("measureTypeName")).strip()
        if not name or not key:
            continue
        weight = numeric(definition.get("weight"))
        if weight is None:
            weight = numeric(summary.get("measureTypeWeight"))
        categories[key] = {
            "name": name, "weight": weight if weighted else None,
            "points": numeric(summary.get("points")), "possible": numeric(summary.get("pointsPossible")),
        }
    if weighted:
        for key, definition in definitions.items():
            name = string(definition.get("name")).strip()
            weight = numeric(definition.get("weight"))
            if key and name and weight is not None and weight > 0:
                categories.setdefault(key, {"name": name, "weight": weight, "points": None, "possible": None})
    return list(categories.values())


def category_summary_rows(raw):
    for item in ([raw] if isinstance(raw, dict) else objects(raw)):
        row = fields(item)
        if "type" in row:
            yield row
        for key in ("assignmentgradecalc", "assignmentgradecalcs", "gradecalc", "gradecalcs"):
            if key in row:
                yield from category_summary_rows(row[key])


def api_categories(mark):
    categories = []
    for row in category_summary_rows(mark.get("gradecalculationsummary")):
        name = string(row.get("type")).strip()
        if name and name.casefold() != "total":
            categories.append({
                "name": name, "weight": numeric(row.get("weight")),
                "points": numeric(row.get("points")), "possible": numeric(row.get("pointspossible")),
            })
    if not any((category["weight"] or 0) > 0 for category in categories):
        for category in categories:
            category["weight"] = None
    return categories


def points_text(points, possible):
    if points is not None and possible is not None:
        return f"{points:g} / {possible:g}"
    if possible is not None:
        return f"{possible:g} points possible"
    return f"{points:g}" if points is not None else ""


def normalize_gradebook(raw, requested=None):
    gradebook = fields(raw)
    period = gradebook.get("reportingperiod")
    if isinstance(period, list):
        period = next(iter(period), {})
    period = fields(period)
    period_name = string(period.get("gradeperiod"))
    periods = []
    active = None
    for item in rows(gradebook.get("reportingperiods"), "reportperiod"):
        info = fields(item)
        index = string(info.get("index"))
        if not index:
            continue
        name = string(info.get("gradeperiod")) or f"Period {index}"
        start = string(info.get("startdate"))
        end = string(info.get("enddate"))
        descriptor = {"id": f"api:{index}:{start}", "name": name, "request": index, "source": "API",
                      "context": " – ".join(filter(None, [start, end]))}
        periods.append(descriptor)
        if (period.get("index") is not None and index == string(period["index"])) or (
            period.get("index") is None and period_name == name and (not period.get("startdate") or start == period["startdate"])
        ):
            active = descriptor
    if requested:
        if (active and active["id"] != requested["id"]) or (period_name and period_name != requested["name"]):
            raise PeriodUnavailable()
        active = requested
        period_name = period_name or requested["name"]
    courses = []
    for item in rows(gradebook.get("courses"), "course"):
        course = fields(item)
        title = string(course.get("title") or course.get("coursename") or "Course")
        marks = rows(course.get("marks"), "mark") or [{}]
        for item_mark in marks:
            mark = fields(item_mark)
            mark_name = string(mark.get("markname"))
            letter = string(mark.get("calculatedscorestring"))
            percent = numeric(mark.get("calculatedscoreraw"))
            assignments = []
            for item_assignment in rows(mark.get("assignments"), "assignment"):
                assignment = fields(item_assignment)
                assignments.append({
                    "title": string(assignment.get("measure") or assignment.get("title") or "Assignment"),
                    "score": string(assignment.get("displayscore") or assignment.get("points") or assignment.get("score"))
                             or points_text(numeric(assignment.get("point")), numeric(assignment.get("pointpossible"))),
                    "date": string(assignment.get("duedate")).split("T")[0],
                })
            courses.append({
                "title": f"{title} ({mark_name})" if len(marks) > 1 and mark_name else title,
                "teacher": string(course.get("staff")), "letter": letter,
                "percent": None if percent == 0 and (not letter or letter.startswith("N/A")) else percent,
                "categories": api_categories(mark),
                "assignments": assignments,
            })
    return {"period": period_name, "period_id": active["id"] if active else "",
            "periods": periods, "courses": courses}
